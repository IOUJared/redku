//! `redku reset`: drop user overrides from the user_edits overlay so a
//! customization returns to the Redku-shipped default, mirroring
//! `ryoku/cli/internal/updater/reset.go`. Touches only overlay files.

use std::fs;
use std::io::{self, BufRead, Write as _};
use std::path::PathBuf;

use crate::sys;
use crate::updater::materialize::{materialize_with, parent_rel, prune_empty_parents};
use crate::updater::Hooks;

/// `redku reset [path...] [-y]`: with paths, reset exactly those
/// (relative to `~/.config`); with none, clear the whole overlay after a
/// confirm. Production entry point (process stdin, default hooks).
pub fn reset(args: &[String]) -> Result<(), String> {
    reset_with(args, &Hooks::default(), &mut io::stdin())
}

/// [`reset`] with injectable seams (Go reads `os.Stdin` directly).
pub fn reset_with(args: &[String], hooks: &Hooks, stdin: &mut dyn io::Read) -> Result<(), String> {
    let mut yes = false;
    let mut paths: Vec<String> = Vec::new();
    for arg in args {
        if arg == "-y" || arg == "--yes" {
            yes = true;
            continue;
        }
        paths.push(arg.clone());
    }

    let edits = sys::user_edits_dir();
    if fs::metadata(&edits).is_err() {
        println!("{}", redku_i18n::t("no user edits to reset"));
        return Ok(());
    }

    let targets: Vec<String> = if paths.is_empty() {
        if !yes
            && !confirm_reset(
                &redku_i18n::tf(
                    "Reset ALL user edits under %s to Redku defaults?",
                    &[&edits],
                ),
                stdin,
            )
        {
            println!("{}", redku_i18n::t("cancelled"));
            return Ok(());
        }
        sys::user_edit_files()?
    } else {
        paths
            .iter()
            .map(|p| p.strip_prefix("./").unwrap_or(p).to_string())
            .collect()
    };

    let base_ok = fs::metadata(sys::base_config_dir()).is_ok_and(|m| m.is_dir());

    let mut removed = 0;
    for rel in &targets {
        let path = PathBuf::from(&edits).join(rel);
        let path_str = path.to_string_lossy().into_owned();
        if !sys::exists(&path_str) {
            println!(
                "{}",
                redku_i18n::tf("  not overridden: %s", &[&rel.as_str()])
            );
            continue;
        }
        fs::remove_file(&path)
            .map_err(|err| redku_i18n::tf("reset %s: %v", &[&rel.as_str(), &err.to_string()]))?;
        prune_empty_parents(&edits, &parent_rel(rel));
        // On a packaged box, clear the live copy so the re-materialize
        // restores the shipped default; on dev, leave it for deploy.
        if base_ok {
            let _ = fs::remove_file(PathBuf::from(sys::config_home()).join(rel));
        }
        removed += 1;
        println!("{}", redku_i18n::tf("  reset %s", &[&rel.as_str()]));
    }
    if removed == 0 {
        return Ok(());
    }

    if base_ok {
        materialize_with(hooks)?;
        println!(
            "{}",
            redku_i18n::t("reverted; run `redku reload` to apply it to the running session")
        );
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::t("run `redku deploy` (dev) or `redku materialize` to re-lay the base")
    );
    Ok(())
}

fn confirm_reset(prompt: &str, stdin: &mut dyn io::Read) -> bool {
    print!("{prompt} [y/N] ");
    let _ = io::stdout().flush();
    let mut reader = io::BufReader::new(stdin);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let answer = line.trim().to_lowercase();
    answer == "y" || answer == "yes"
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    struct Fixture {
        base: PathBuf,
        dest: PathBuf,
        home: PathBuf,
        hooks: Hooks,
        _guard: EnvGuard,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn fixture() -> Fixture {
        let lock = env_lock();
        let base = temp_dir("reset-base");
        let dest = temp_dir("reset-dest");
        let state = temp_dir("reset-state");
        let home = temp_dir("reset-home");
        let share = temp_dir("reset-share-empty");
        let guard = EnvGuard::set(&[
            ("REDKU_CONFIG_BASE", &base.to_string_lossy()),
            ("XDG_CONFIG_HOME", &dest.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
            ("HOME", &home.to_string_lossy()),
            ("REDKU_SHARE_ROOT", &share.to_string_lossy()),
            ("REDKU_REPO", ""),
        ]);
        let hooks = Hooks {
            provider_installed: Rc::new(|_| false),
            ..Hooks::default()
        };
        Fixture {
            base,
            dest,
            home,
            hooks,
            _guard: guard,
            _lock: lock,
        }
    }

    fn edits_dir(fx: &Fixture) -> PathBuf {
        fx.dest.join("redku").join("user_edits")
    }

    #[test]
    fn reset_single_path_restores_base() {
        let fx = fixture();
        let rel = "hypr/modules/binds.lua";
        write_file(&fx.base.join(rel), "-- base v1\n");
        write_file(&fx.dest.join(rel), "-- mine\n");
        write_file(&edits_dir(&fx).join(rel), "-- mine\n");

        let args = vec![rel.to_string()];
        let mut stdin = Cursor::new(Vec::new());
        reset_with(&args, &fx.hooks, &mut stdin).unwrap();

        assert!(!edits_dir(&fx).join(rel).exists(), "fork should be dropped");
        assert_eq!(
            std::fs::read_to_string(fx.dest.join(rel)).unwrap(),
            "-- base v1\n",
            "live copy should return to the shipped default"
        );
    }

    #[test]
    fn reset_all_confirmed_via_stdin() {
        let fx = fixture();
        write_file(&fx.base.join("a.conf"), "base-a\n");
        write_file(&fx.base.join("b.conf"), "base-b\n");
        write_file(&fx.dest.join("a.conf"), "mine-a\n");
        write_file(&fx.dest.join("b.conf"), "mine-b\n");
        write_file(&edits_dir(&fx).join("a.conf"), "mine-a\n");
        write_file(&edits_dir(&fx).join("b.conf"), "mine-b\n");

        let mut stdin = Cursor::new(b"y\n".to_vec());
        reset_with(&[], &fx.hooks, &mut stdin).unwrap();

        assert!(!edits_dir(&fx).join("a.conf").exists());
        assert!(!edits_dir(&fx).join("b.conf").exists());
        assert_eq!(
            std::fs::read_to_string(fx.dest.join("a.conf")).unwrap(),
            "base-a\n"
        );
        assert_eq!(
            std::fs::read_to_string(fx.dest.join("b.conf")).unwrap(),
            "base-b\n"
        );
    }

    #[test]
    fn reset_all_declined_keeps_everything() {
        let fx = fixture();
        write_file(&edits_dir(&fx).join("a.conf"), "mine-a\n");
        let mut stdin = Cursor::new(b"n\n".to_vec());
        reset_with(&[], &fx.hooks, &mut stdin).unwrap();
        assert!(edits_dir(&fx).join("a.conf").exists());
    }

    #[test]
    fn reset_yes_flag_skips_confirm() {
        let fx = fixture();
        write_file(&edits_dir(&fx).join("a.conf"), "mine-a\n");
        let args = vec!["-y".to_string()];
        let mut stdin = Cursor::new(Vec::new());
        reset_with(&args, &fx.hooks, &mut stdin).unwrap();
        assert!(!edits_dir(&fx).join("a.conf").exists());
    }

    #[test]
    fn reset_no_overlay_is_a_noop() {
        let fx = fixture();
        std::fs::remove_dir_all(fx.dest.join("redku")).ok();
        let mut stdin = Cursor::new(Vec::new());
        reset_with(&["a.conf".to_string()], &fx.hooks, &mut stdin).unwrap();
    }

    #[test]
    fn reset_unoverridden_path_leaves_live_alone() {
        let fx = fixture();
        write_file(&fx.base.join("a.conf"), "base-a\n");
        write_file(&fx.dest.join("a.conf"), "mine-a\n");
        // overlay dir exists but the named path is not overridden
        std::fs::create_dir_all(edits_dir(&fx)).unwrap();
        let mut stdin = Cursor::new(Vec::new());
        reset_with(&["a.conf".to_string()], &fx.hooks, &mut stdin).unwrap();
        assert_eq!(
            std::fs::read_to_string(fx.dest.join("a.conf")).unwrap(),
            "mine-a\n"
        );
    }

    #[test]
    fn reset_without_base_leaves_live_copy() {
        let fx = fixture();
        let rel = "a.conf";
        write_file(&fx.dest.join(rel), "mine-a\n");
        write_file(&edits_dir(&fx).join(rel), "mine-a\n");
        std::env::set_var(
            "REDKU_CONFIG_BASE",
            fx.home.join("absent-base").to_string_lossy().as_ref(),
        );

        let mut stdin = Cursor::new(Vec::new());
        reset_with(&[rel.to_string()], &fx.hooks, &mut stdin).unwrap();

        assert!(!edits_dir(&fx).join(rel).exists(), "fork dropped");
        assert_eq!(
            std::fs::read_to_string(fx.dest.join(rel)).unwrap(),
            "mine-a\n",
            "on dev (no base) the live copy stays for deploy to re-lay"
        );
    }
}
