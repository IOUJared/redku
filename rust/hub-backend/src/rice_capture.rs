//! `rice capture` CLI parsing. Mirrors `rice_capture.go`: refuses to replace
//! a saved rice unless `--force` is given.

use std::io::Write;

use super::{capture_rice, print_json, rices_dir, slugify};

pub fn run_rice_capture(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let mut force = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--help" | "-h" => {
                out.write_all(b"usage: redku-hub rice capture [--force] <name> [all|layer ...]\n")
                    .map_err(|err| err.to_string())?;
                out.write_all(
                    b"Save the current desktop look. Use --force to replace a saved rice.\n",
                )
                .map_err(|err| err.to_string())?;
                return Ok(());
            }
            "--force" => force = true,
            _ => {
                if arg.trim().starts_with('-') {
                    return Err(format!("rice capture: unknown option {arg:?}"));
                }
                positional.push(arg.clone());
            }
        }
    }
    let Some(name) = positional.first() else {
        return Err("rice capture needs a name".to_string());
    };
    let slug = slugify(name);
    if slug.is_empty() {
        return Err("a rice needs a name".to_string());
    }
    if !force {
        let path = rices_dir().join(&slug).join("rice.json");
        match std::fs::metadata(&path) {
            Ok(_) => return Err(format!("rice {slug:?} exists; pass --force to replace it")),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("check saved rice {slug:?}: {err}")),
        }
    }
    let rice = capture_rice(name, &positional[1..])?;
    print_json(out, &serde_json::to_value(&rice).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvSaved {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvSaved {
        fn set(pairs: &[(&'static str, &std::path::Path)]) -> EnvSaved {
            let mut saved = Vec::new();
            for (key, value) in pairs {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvSaved { saved }
        }
    }

    impl Drop for EnvSaved {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn setup(label: &str) -> (crate::test_support::TempDir, EnvSaved) {
        let root = crate::test_support::TempDir::new(label);
        let env = EnvSaved::set(&[
            ("HOME", root.path()),
            ("XDG_CONFIG_HOME", &root.path().join("config")),
            ("XDG_STATE_HOME", &root.path().join("state")),
            ("XDG_CACHE_HOME", &root.path().join("cache")),
        ]);
        (root, env)
    }

    fn run(args: &[&str]) -> (Result<(), String>, Vec<u8>) {
        let mut out: Vec<u8> = Vec::new();
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let result = super::super::run_rice(&owned, &mut out);
        (result, out)
    }

    #[test]
    fn capture_protects_saved_rice() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("capture-protect");
        let path = rices_dir().join("my-setup/rice.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original =
            br#"{"name":"My Setup","slug":"my-setup","look":{"shell":{"barStyle":"qsbar"}}}"#;
        std::fs::write(&path, original).unwrap();
        for name in ["My Setup", "my-setup", "my setup"] {
            let (err, _) = run(&["capture", name]);
            let err = err.unwrap_err();
            assert!(err.contains("--force"), "{err}");
            assert_eq!(std::fs::read(&path).unwrap(), original, "{name}");
        }
    }

    #[test]
    fn capture_force_replaces() {
        let _lock = crate::test_support::env_lock();
        for args in [
            vec!["capture", "--force", "My Setup", "input"],
            vec!["capture", "My Setup", "all", "--force"],
        ] {
            let (_root, _env) = setup("capture-force");
            let path = rices_dir().join("my-setup/rice.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"old saved rice").unwrap();
            super::super::write_desktop_store_for_test(r#"{"input":{"sensitivity":0.2}}"#).unwrap();
            let (result, out) = run(&args);
            result.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(value["slug"], "my-setup");
            assert!(
                value["layers"]["input"].is_object()
                    || value["layers"]["input"].is_array()
                    || !value["layers"]["input"].is_null(),
                "{value}"
            );
            let saved = super::super::load_rice_from(path.parent().unwrap()).unwrap();
            assert_eq!(saved.slug, "my-setup");
        }
    }

    #[test]
    fn capture_help_and_invalid_names_do_not_write() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("capture-invalid");
        for flag in ["--help", "-h"] {
            let (result, out) = run(&["capture", flag]);
            result.unwrap();
            assert!(!String::from_utf8_lossy(&out).trim().is_empty());
        }
        for args in [
            vec!["capture"],
            vec!["capture", "--force"],
            vec!["capture", "-my-rice"],
            vec!["capture", " -my-rice"],
            vec!["capture", "--unknown"],
            vec!["capture", ""],
        ] {
            let (result, _) = run(&args);
            assert!(result.is_err(), "{args:?} succeeded");
        }
        assert!(!rices_dir().exists(), "invalid capture created a rice dir");
    }

    #[test]
    fn capture_creates_new_rice() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("capture-new");
        let (result, _) = run(&["capture", "New Setup"]);
        result.unwrap();
        let rice = super::super::load_rice_from(&rices_dir().join("new-setup")).unwrap();
        assert_eq!(rice.slug, "new-setup");
    }
}
