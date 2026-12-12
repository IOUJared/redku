//! The browser theme host, mirroring
//! `doctor/reconcile_browser.go`: install the native-messaging host
//! so the Redku browser extension can reach the palette daemon. It
//! writes a small launcher (execs `redku-shell browser-host`) and a
//! host manifest into every browser profile root that exists.
//! No-op when no supported browser is present; idempotent.

use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;

const BROWSER_HOST_NAME: &str = "ryoku_theme";
const BROWSER_FIREFOX_EXT: &str = "ryoku-theme@ryoku.arch";
const BROWSER_CHROMIUM_ID: &str = "mcmfbdeecgccbnlekdmalihgmpbplcij";

struct BrowserTarget {
    probe: &'static str,
    dirs: Vec<PathBuf>,
    manifest: serde_json::Map<String, serde_json::Value>,
}

pub(crate) fn reconcile_browser_theme(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let home = super::paths::home_dir();
    if home.is_empty() {
        return super::ok_res(redku_i18n::t("no HOME"));
    }
    let home_path = PathBuf::from(&home);
    let launcher = browser_data_home().join("redku/redku-browser-host");

    // Firefox family keys on allowed_extensions; Chromium on allowed_origins.
    let mut ff_manifest = serde_json::Map::new();
    ff_manifest.insert(
        "name".to_string(),
        serde_json::Value::String(BROWSER_HOST_NAME.to_string()),
    );
    ff_manifest.insert(
        "description".to_string(),
        serde_json::Value::String("Redku palette host".to_string()),
    );
    ff_manifest.insert(
        "path".to_string(),
        serde_json::Value::String(launcher.to_string_lossy().into_owned()),
    );
    ff_manifest.insert(
        "type".to_string(),
        serde_json::Value::String("stdio".to_string()),
    );
    ff_manifest.insert(
        "allowed_extensions".to_string(),
        serde_json::Value::Array(vec![serde_json::Value::String(
            BROWSER_FIREFOX_EXT.to_string(),
        )]),
    );
    let mut cr_manifest = ff_manifest.clone();
    cr_manifest.remove("allowed_extensions");
    cr_manifest.insert(
        "allowed_origins".to_string(),
        serde_json::Value::Array(vec![serde_json::Value::String(format!(
            "chrome-extension://{BROWSER_CHROMIUM_ID}/"
        ))]),
    );

    // A browser family is present when its probe dir exists; the host
    // manifest then goes into each of its native-messaging dirs. Zen
    // keeps profiles under ~/.config/zen but resolves manifests from
    // ~/.mozilla, so probe the XDG dir and install into ~/.mozilla.
    let targets: Vec<BrowserTarget> = vec![
        BrowserTarget {
            probe: ".mozilla",
            dirs: vec![home_path.join(".mozilla/native-messaging-hosts")],
            manifest: ff_manifest.clone(),
        },
        BrowserTarget {
            probe: ".librewolf",
            dirs: vec![home_path.join(".librewolf/native-messaging-hosts")],
            manifest: ff_manifest.clone(),
        },
        BrowserTarget {
            probe: ".config/zen",
            dirs: vec![home_path.join(".mozilla/native-messaging-hosts")],
            manifest: ff_manifest.clone(),
        },
        BrowserTarget {
            probe: ".config/chromium",
            dirs: vec![home_path.join(".config/chromium/NativeMessagingHosts")],
            manifest: cr_manifest.clone(),
        },
        BrowserTarget {
            probe: ".config/google-chrome",
            dirs: vec![home_path.join(".config/google-chrome/NativeMessagingHosts")],
            manifest: cr_manifest.clone(),
        },
        BrowserTarget {
            probe: ".config/BraveSoftware/Brave-Browser",
            dirs: vec![home_path.join(".config/BraveSoftware/Brave-Browser/NativeMessagingHosts")],
            manifest: cr_manifest.clone(),
        },
        BrowserTarget {
            probe: ".config/microsoft-edge",
            dirs: vec![home_path.join(".config/microsoft-edge/NativeMessagingHosts")],
            manifest: cr_manifest.clone(),
        },
        BrowserTarget {
            probe: ".config/vivaldi",
            dirs: vec![home_path.join(".config/vivaldi/NativeMessagingHosts")],
            manifest: cr_manifest,
        },
    ];

    let mut pending: Vec<String> = Vec::new();
    let mut did: Vec<String> = Vec::new();
    let mut present = false;
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut launcher_ok = launcher_current(&launcher);
    for target in &targets {
        if !crate::sys::exists(&home_path.join(target.probe).to_string_lossy()) {
            continue;
        }
        present = true;
        for dir in &target.dirs {
            let manifest_path = dir.join(format!("{BROWSER_HOST_NAME}.json"));
            if !seen.insert(manifest_path.clone()) {
                continue;
            }
            if launcher_ok && manifest_current(&manifest_path, &target.manifest, &launcher) {
                continue;
            }
            if check_only {
                pending.push(dir.to_string_lossy().into_owned());
                continue;
            }
            if let Err(err) = write_launcher(&launcher) {
                return super::fail_res(redku_i18n::tf(
                    "could not write the browser host launcher: %v",
                    &[&err],
                ));
            }
            launcher_ok = true;
            if let Err(err) = write_manifest_json(&manifest_path, &target.manifest) {
                return super::fail_res(redku_i18n::tf(
                    "could not install the host manifest for %s: %v",
                    &[&dir.to_string_lossy(), &err],
                ));
            }
            did.push(dir.to_string_lossy().into_owned());
        }
    }

    if !present {
        return super::ok_res(redku_i18n::t("no supported browser present"));
    }
    if check_only && !pending.is_empty() {
        return super::would_res(redku_i18n::tf(
            "install the Redku browser host for: %s",
            &[&pending.join(", ")],
        ));
    }
    if !did.is_empty() {
        return super::fixed_res(redku_i18n::tf(
            "installed the browser host for: %s",
            &[&did.join(", ")],
        ));
    }
    super::ok_res(redku_i18n::t("browser host installed"))
}

fn browser_data_home() -> PathBuf {
    let value = std::env::var("XDG_DATA_HOME").unwrap_or_default();
    if !value.is_empty() {
        PathBuf::from(value)
    } else {
        PathBuf::from(super::paths::home_dir()).join(".local/share")
    }
}

/// Whether the host manifest already exists pointing at our
/// launcher, so a run that changes nothing stays a no-op.
fn manifest_current(
    path: &std::path::Path,
    want: &serde_json::Map<String, serde_json::Value>,
    _launcher: &std::path::Path,
) -> bool {
    let Ok(body) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(got) = serde_json::from_str::<serde_json::Value>(&body) else {
        return false;
    };
    got.get("path").and_then(|v| v.as_str()) == Some(&_launcher.to_string_lossy())
        && got.get("name") == want.get("name")
}

/// Whether the launcher exists and still execs the host, so a
/// deleted or stale one is repaired rather than silently left
/// broken.
fn launcher_current(path: &std::path::Path) -> bool {
    let Ok(body) = std::fs::read_to_string(path) else {
        return false;
    };
    body.contains("browser-host")
}

/// Writes the tiny exec shim the browser runs. It bakes redku-shell's
/// absolute path (a browser spawns the host directly, not through a
/// login shell, so PATH is not guaranteed), falling back to a bare
/// name if it is not on PATH yet.
fn write_launcher(path: &std::path::Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let bin = crate::sys::look_path("redku-shell").unwrap_or_else(|| "redku-shell".to_string());
    let body = format!("#!/bin/sh\nexec {bin} browser-host \"$@\"\n");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o755)
        .open(path)
        .map_err(|err| err.to_string())?;
    use std::io::Write as _;
    file.write_all(body.as_bytes())
        .map_err(|err| err.to_string())
}

fn write_manifest_json(
    path: &std::path::Path,
    manifest: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text =
        super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(manifest.clone()));
    std::fs::write(path, text).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn browser_theme_installs_for_present_browsers() {
        let _lock = env_lock();
        let home = temp_dir("browser-theme-home");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        // Firefox present, Chromium present.
        std::fs::create_dir_all(home.join(".mozilla")).unwrap();
        std::fs::create_dir_all(home.join(".config/chromium")).unwrap();
        let hooks = super::super::Hooks::default();

        let result = reconcile_browser_theme(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!home.join(".mozilla/native-messaging-hosts").exists());

        let result = reconcile_browser_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let ff = home.join(".mozilla/native-messaging-hosts/ryoku_theme.json");
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&ff).unwrap()).unwrap();
        assert_eq!(parsed["name"], "ryoku_theme");
        assert_eq!(parsed["allowed_extensions"][0], BROWSER_FIREFOX_EXT);
        let launcher = parsed["path"].as_str().unwrap().to_string();
        assert!(launcher_current(std::path::Path::new(&launcher)));
        let cr = home.join(".config/chromium/NativeMessagingHosts/ryoku_theme.json");
        let parsed_cr: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cr).unwrap()).unwrap();
        assert_eq!(
            parsed_cr["allowed_origins"][0],
            format!("chrome-extension://{BROWSER_CHROMIUM_ID}/")
        );

        // Second run is a no-op.
        let result = reconcile_browser_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn browser_theme_zen_installs_into_mozilla_dir() {
        let _lock = env_lock();
        let home = temp_dir("browser-theme-zen");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        std::fs::create_dir_all(home.join(".config/zen")).unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_browser_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(home
            .join(".mozilla/native-messaging-hosts/ryoku_theme.json")
            .exists());
    }

    #[test]
    fn browser_theme_no_browser_is_ok() {
        let _lock = env_lock();
        let home = temp_dir("browser-theme-none");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        let hooks = super::super::Hooks::default();
        let result = reconcile_browser_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("no supported browser"), "{result:?}");
    }
}
