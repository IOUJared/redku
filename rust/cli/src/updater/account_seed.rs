//! Seeding a fresh account's Redku files (brand art, decor, npm prefix)
//! and queueing the default rice, mirroring
//! `ryoku/cli/internal/updater/account_seed.go`. Runs at the end of
//! materialize; a failure only warns.

use std::fs;
use std::path::{Path, PathBuf};

use crate::sys;
use crate::updater::Hooks;

const DEFAULT_RICE_SLUG: &str = "default";

/// One file to lay into the new account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSeedCopy {
    pub src: String,
    pub dst: String,
}

/// The seed work for one account: files to copy, and whether to queue the
/// default rice (consumed by redku-session-intro once the shell is up).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AccountSeedPlan {
    pub copies: Vec<AccountSeedCopy>,
    pub queue_rice: bool,
}

impl AccountSeedPlan {
    pub fn empty(&self) -> bool {
        self.copies.is_empty() && !self.queue_rice
    }
}

#[derive(Default)]
struct AccountSeedState {
    root: bool,
    files: Vec<AccountSeedCopy>,
    present: std::collections::HashSet<String>,
    // shell.json means the account is in use and its look is the user's
    shell_store: bool,
    active_rice: bool,
    rice_pending: bool,
    default_rice: bool,
}

fn plan_account_seed(state: &AccountSeedState) -> AccountSeedPlan {
    let mut plan = AccountSeedPlan::default();
    if state.root {
        return plan;
    }
    for file in &state.files {
        if !state.present.contains(&file.dst) {
            plan.copies.push(file.clone());
        }
    }
    plan.queue_rice =
        state.default_rice && !state.shell_store && !state.active_rice && !state.rice_pending;
    plan
}

fn account_share_root() -> String {
    let cleaned = sys::path_clean(&std::env::var("REDKU_SHARE_ROOT").unwrap_or_default());
    if Path::new(&cleaned).is_absolute() {
        cleaned
    } else {
        "/usr/share/redku".to_string()
    }
}

fn system_rices_dir() -> String {
    match std::env::var("REDKU_SYSTEM_RICES_DIR") {
        Ok(v) if !v.is_empty() => v,
        _ => PathBuf::from(account_share_root())
            .join("rices")
            .to_string_lossy()
            .into_owned(),
    }
}

fn default_rice_marker() -> String {
    PathBuf::from(sys::state_dir())
        .join("default-rice-pending")
        .to_string_lossy()
        .into_owned()
}

fn account_seed_source(hooks: &Hooks, repo_rel: &str, share_rel: &str) -> String {
    let repo = (hooks.account_repo)();
    if !repo.is_empty() {
        let candidate = PathBuf::from(&repo).join(repo_rel);
        if sys::path_present(&candidate.to_string_lossy()) {
            return candidate.to_string_lossy().into_owned();
        }
    }
    let candidate = PathBuf::from(account_share_root()).join(share_rel);
    if sys::path_present(&candidate.to_string_lossy()) {
        return candidate.to_string_lossy().into_owned();
    }
    String::new()
}

fn dir_seed_files(src: &str, dst: &str) -> Vec<AccountSeedCopy> {
    if src.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(src) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            out.push(AccountSeedCopy {
                src: PathBuf::from(src)
                    .join(&name)
                    .to_string_lossy()
                    .into_owned(),
                dst: PathBuf::from(dst)
                    .join(&name)
                    .to_string_lossy()
                    .into_owned(),
            });
        }
    }
    out
}

// accounts the installer never set up start from /etc/skel; only missing
// files are laid
fn account_seed_now(hooks: &Hooks) -> AccountSeedState {
    let home = sys::home();
    let mut state = AccountSeedState {
        // SAFETY: geteuid(2) is async-signal-safe and infallible.
        root: unsafe { libc::geteuid() } == 0,
        ..AccountSeedState::default()
    };
    let brand_dst = PathBuf::from(&home)
        .join(".local/share/redku/assets/brand")
        .to_string_lossy()
        .into_owned();
    state.files.extend(dir_seed_files(
        &account_seed_source(hooks, "ryoku/assets/brand", "brand"),
        &brand_dst,
    ));
    let decor_dst = PathBuf::from(sys::pictures_dir())
        .join("ryodecors")
        .to_string_lossy()
        .into_owned();
    state.files.extend(dir_seed_files(
        &account_seed_source(hooks, "ryoku/assets/ryodecors", "ryodecors"),
        &decor_dst,
    ));
    let npmrc_src = account_seed_source(hooks, "ryoku/apps/npm/npmrc", "npmrc");
    if !npmrc_src.is_empty() {
        state.files.push(AccountSeedCopy {
            src: npmrc_src,
            dst: PathBuf::from(&home)
                .join(".npmrc")
                .to_string_lossy()
                .into_owned(),
        });
    }
    for file in &state.files {
        if sys::path_present(&file.dst) {
            state.present.insert(file.dst.clone());
        }
    }
    let redku_dir = PathBuf::from(sys::config_home()).join("redku");
    state.shell_store = sys::path_present(&redku_dir.join("shell.json").to_string_lossy());
    state.active_rice = fs::read_to_string(redku_dir.join("rices").join(".active"))
        .map(|active| !active.trim().is_empty())
        .unwrap_or(false);
    state.rice_pending = sys::path_present(&default_rice_marker());
    state.default_rice = sys::exists(
        &PathBuf::from(system_rices_dir())
            .join(DEFAULT_RICE_SLUG)
            .join("rice.json")
            .to_string_lossy(),
    );
    state
}

/// Plans the account seed for the current account.
pub fn plan_account_seed_now(hooks: &Hooks) -> AccountSeedPlan {
    plan_account_seed(&account_seed_now(hooks))
}

/// Lays the planned copies and queues the default rice.
pub fn apply_account_seed(plan: &AccountSeedPlan) -> Result<(), String> {
    for copy in &plan.copies {
        if sys::path_present(&copy.dst) {
            continue;
        }
        sys::copy_file(&copy.src, &copy.dst)
            .map_err(|err| redku_i18n::tf("seed %s: %v", &[&copy.dst, &err]))?;
    }
    if !plan.queue_rice {
        return Ok(());
    }
    let marker = default_rice_marker();
    let marker_path = Path::new(&marker);
    if let Some(parent) = marker_path.parent() {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o755);
        builder
            .create(parent)
            .map_err(|err| redku_i18n::tf("queue the default rice: %v", &[&err.to_string()]))?;
    }
    sys::write_file(&marker, &format!("{DEFAULT_RICE_SLUG}\n"), 0o644)
        .map_err(|err| redku_i18n::tf("queue the default rice: %v", &[&err]))?;
    Ok(())
}

// a login must not wait on art files, so a failure only warns
pub fn seed_account(hooks: &Hooks) {
    let plan = plan_account_seed_now(hooks);
    if plan.empty() {
        return;
    }
    if let Err(err) = apply_account_seed(&plan) {
        eprintln!(
            "{}",
            redku_i18n::tf("could not set up this account's Redku files: %v", &[&err])
        );
        return;
    }
    if !plan.copies.is_empty() {
        println!(
            "{}",
            redku_i18n::tf(
                "seeded %d Redku file(s) into this account (brand art, decor art, npm prefix)",
                &[&plan.copies.len()]
            )
        );
    }
    if plan.queue_rice {
        println!(
            "{}",
            redku_i18n::t("the default rice will be applied when the desktop starts")
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use crate::updater::materialize::materialize_with;
    use crate::updater::Hooks;

    struct AccountFixture {
        home: PathBuf,
        state: PathBuf,
        _guard: EnvGuard,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn new_fixture() -> AccountFixture {
        let lock = env_lock();
        let home = temp_dir("account-home");
        let share = temp_dir("account-share");
        let state = home.join(".local").join("state");
        let base = temp_dir("account-base");
        write_file(&base.join("fastfetch/config.jsonc"), "{}\n");
        let guard = EnvGuard::set(&[
            ("REDKU_CONFIG_BASE", &base.to_string_lossy()),
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &home.join(".config").to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
            ("XDG_PICTURES_DIR", ""),
            ("REDKU_SHARE_ROOT", &share.to_string_lossy()),
            ("REDKU_REPO", ""),
        ]);
        write_file(&share.join("brand/fastfetch-emblem.png"), "emblem");
        write_file(&share.join("brand/logo-mark.png"), "mark");
        write_file(&share.join("ryodecors/placard.png"), "decor");
        write_file(&share.join("npmrc"), "prefix=${HOME}/.local\n");
        write_file(&share.join("rices/default/rice.json"), "{}\n");
        AccountFixture {
            home,
            state,
            _guard: guard,
            _lock: lock,
        }
    }

    fn seeded(fixture: &AccountFixture) -> Vec<(PathBuf, &'static str)> {
        vec![
            (
                fixture
                    .home
                    .join(".local/share/redku/assets/brand/fastfetch-emblem.png"),
                "emblem",
            ),
            (
                fixture
                    .home
                    .join(".local/share/redku/assets/brand/logo-mark.png"),
                "mark",
            ),
            (fixture.home.join("Pictures/ryodecors/placard.png"), "decor"),
            (fixture.home.join(".npmrc"), "prefix=${HOME}/.local\n"),
        ]
    }

    fn read_or_empty(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    // A second account's first login runs materialize on a home that holds
    // only /etc/skel: it must end up with what the installer gave the first
    // account.
    #[test]
    fn materialize_seeds_a_new_account() {
        let fixture = new_fixture();
        let hooks = Hooks::default();
        for _ in 0..2 {
            materialize_with(&hooks).unwrap();
            for (path, want) in seeded(&fixture) {
                assert_eq!(read_or_empty(&path), want, "{}", path.display());
            }
            let marker = fixture.state.join("redku/default-rice-pending");
            assert_eq!(
                read_or_empty(&marker),
                "default\n",
                "default rice marker = {:?}",
                read_or_empty(&marker)
            );
        }
    }

    // An account already in use keeps every file it has and never gets the
    // default rice pushed over its look, rice or not.
    #[test]
    fn materialize_leaves_a_customised_account_alone() {
        let fixture = new_fixture();
        for (path, _) in seeded(&fixture) {
            write_file(&path, "mine");
        }
        write_file(
            &fixture.home.join(".config/redku/shell.json"),
            "{\"barStyle\":\"kairos\"}",
        );
        materialize_with(&Hooks::default()).unwrap();
        for (path, _) in seeded(&fixture) {
            assert_eq!(
                read_or_empty(&path),
                "mine",
                "{} kept, was replaced",
                path.display()
            );
        }
        assert_eq!(
            read_or_empty(&fixture.home.join(".config/redku/shell.json")),
            "{\"barStyle\":\"kairos\"}"
        );
        assert!(
            std::fs::symlink_metadata(fixture.state.join("redku/default-rice-pending"))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "an account in use must not get the default rice queued"
        );
    }

    #[test]
    fn plan_account_seed_rice() {
        // (state updates, want QueueRice)
        let cases: Vec<(AccountSeedState, bool)> = vec![
            (
                AccountSeedState {
                    default_rice: true,
                    ..AccountSeedState::default()
                },
                true,
            ),
            (AccountSeedState::default(), false),
            (
                AccountSeedState {
                    default_rice: true,
                    shell_store: true,
                    ..AccountSeedState::default()
                },
                false,
            ),
            (
                AccountSeedState {
                    default_rice: true,
                    active_rice: true,
                    ..AccountSeedState::default()
                },
                false,
            ),
            (
                AccountSeedState {
                    default_rice: true,
                    rice_pending: true,
                    ..AccountSeedState::default()
                },
                false,
            ),
            (
                AccountSeedState {
                    default_rice: true,
                    root: true,
                    ..AccountSeedState::default()
                },
                false,
            ),
        ];
        for (state, want) in cases {
            assert_eq!(plan_account_seed(&state).queue_rice, want);
        }
    }
}
