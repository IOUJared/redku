//! The neutral compositor-switch backend. Mirrors `wm.go`: `list` reports
//! every provider, `preview` reports what a switch would cost (including the
//! reclaim set for leaving the active compositor). It mutates nothing.

use std::io::Write;
use std::path::Path;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
struct WmProviderRow {
    name: String,
    package: String,
    #[serde(rename = "configDir")]
    config_dir: String,
    installed: bool,
    available: bool,
    selectable: bool,
    reason: String,
    deployed: bool,
    active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    caps: Option<redku_wm_protocol::Caps>,
}

#[derive(Debug, Clone, Serialize)]
struct WmPreviewReport {
    target: String,
    active: String,
    package: String,
    #[serde(rename = "configDir")]
    config_dir: String,
    installed: bool,
    available: bool,
    selectable: bool,
    deployed: bool,
    #[serde(rename = "keybindCount")]
    keybind_count: i64,
    exact: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    provider: String,
    unhonored: Vec<redku_wm_protocol::Unhonored>,
    #[serde(rename = "reloadNeeded")]
    reload_needed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reclaim: Option<redku_wm::reclaim::ReclaimSet>,
}

pub fn run_wm(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("wm needs list|preview".to_string());
    }
    match args[0].as_str() {
        "list" => wm_list(out),
        "preview" => {
            if args.len() < 2 {
                return Err("wm preview needs a name".to_string());
            }
            wm_preview(&args[1], out)
        }
        _ => Err("wm needs list|preview".to_string()),
    }
}

fn wm_package(name: &str) -> String {
    format!("redku-desktop-{name}")
}

fn wm_selectable(package_available: bool, deployed: bool) -> bool {
    package_available || deployed
}

fn wm_deployed(name: &str) -> bool {
    let client = redku_wm::Client::open_named(name);
    if client.caps().is_err() {
        return false;
    }
    let dir = redku_wm::detect::config_dir_of(name);
    if dir.is_empty() {
        return false;
    }
    if std::fs::metadata(crate::paths::config_home().join(&dir)).is_err() {
        return false;
    }
    redku_wm::detect::session_ready(name)
}

fn pkg_available(pkg: &str) -> bool {
    std::process::Command::new("redku-host")
        .args(["pkg", "available", pkg])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn pkg_installed(pkg: &str) -> bool {
    std::process::Command::new("redku-host")
        .args(["pkg", "installed", pkg])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn pkg_unavailable_reason(pkg: &str) -> String {
    match std::process::Command::new("redku-host")
        .args(["pkg", "why", pkg])
        .output()
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => String::new(),
    }
}

fn wm_list(out: &mut dyn Write) -> Result<(), String> {
    let detection = redku_wm::detect::detect();
    let mut rows = Vec::new();
    for name in redku_wm::detect::providers() {
        let pkg = wm_package(name);
        let available = pkg_available(&pkg);
        let deployed = wm_deployed(name);
        let selectable = wm_selectable(available, deployed);
        let reason = if selectable {
            String::new()
        } else {
            pkg_unavailable_reason(&pkg)
        };
        let installed = pkg_installed(&pkg);
        let caps = redku_wm::Client::open_named(name).caps().ok();
        rows.push(WmProviderRow {
            name: name.to_string(),
            package: pkg,
            config_dir: redku_wm::detect::config_dir_of(name),
            installed,
            available,
            selectable,
            reason,
            deployed,
            active: detection.live && detection.name == name,
            caps,
        });
    }
    crate::rice::print_json(out, &serde_json::to_value(&rows).unwrap())
}

fn wm_known(name: &str) -> bool {
    redku_wm::detect::providers().contains(&name)
}

fn wm_preview(name: &str, out: &mut dyn Write) -> Result<(), String> {
    if !wm_known(name) {
        return Err(format!("unknown compositor {name:?}"));
    }
    let store = crate::rice::desktop_store_path();
    let available = pkg_available(&wm_package(name));
    let deployed = wm_deployed(name);
    let active = redku_wm::detect::detect().name;
    let mut report = WmPreviewReport {
        target: name.to_string(),
        active: active.clone(),
        package: wm_package(name),
        config_dir: redku_wm::detect::config_dir_of(name),
        installed: pkg_installed(&wm_package(name)),
        available,
        selectable: wm_selectable(available, deployed),
        deployed,
        keybind_count: store_keybind_count(&store),
        exact: false,
        provider: String::new(),
        unhonored: Vec::new(),
        reload_needed: false,
        reclaim: None,
    };
    if let Ok(rep) = redku_wm::Client::open_named(name).dry_run(&store.display().to_string()) {
        report.exact = true;
        report.provider = rep.provider;
        report.reload_needed = rep.reload_needed;
        if !rep.unhonored.is_empty() {
            report.unhonored = rep.unhonored;
        }
    }
    if !report.active.is_empty() && report.active != name {
        if let Ok(rs) = redku_wm::reclaim::reclaim(&report.active, name) {
            report.reclaim = Some(rs);
        }
    }
    crate::rice::print_json(out, &serde_json::to_value(&report).unwrap())
}

fn store_keybind_count(store: &Path) -> i64 {
    let Ok(raw) = std::fs::read(store) else {
        return 0;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return 0;
    };
    let Some(desktop) = value.get("desktop") else {
        return 0;
    };
    json_len(desktop.get("keybinds")) + json_len(desktop.get("keybindRebinds"))
}

fn json_len(value: Option<&serde_json::Value>) -> i64 {
    match value {
        Some(serde_json::Value::Array(items)) => items.len() as i64,
        Some(serde_json::Value::Object(map)) => map.len() as i64,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct EnvSaved {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvSaved {
        fn set(pairs: Vec<(&'static str, Option<String>)>) -> EnvSaved {
            let mut saved = Vec::new();
            for (key, value) in pairs {
                saved.push((key, std::env::var_os(key)));
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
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

    #[test]
    fn selectable_accepts_package_or_deployment() {
        assert!(wm_selectable(true, false));
        assert!(wm_selectable(false, true));
        assert!(wm_selectable(true, true));
        assert!(!wm_selectable(false, false));
    }

    #[test]
    fn list_includes_unavailable_reason() {
        let _lock = crate::test_support::env_lock();
        let providers = redku_wm::detect::providers();
        assert!(!providers.is_empty());
        let pkg = wm_package(providers[0]);
        const REASON: &str = "This desktop is not packaged for this host yet.";
        let bin = crate::test_support::TempDir::new("wm-host-bin");
        let home = crate::test_support::TempDir::new("wm-home");
        let script = "#!/bin/sh\ncase \"$1:$2:$3\" in\n  \"pkg:available:$REDKU_TEST_AVAILABLE_PACKAGE\") exit 0 ;;\n  \"pkg:why:$REDKU_TEST_UNAVAILABLE_PACKAGE\") printf '%s\\n' \"$REDKU_TEST_UNAVAILABLE_REASON\"; exit 0 ;;\n  *) exit 1 ;;\nesac\n";
        let host = bin.path().join("redku-host");
        std::fs::write(&host, script).unwrap();
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _env = EnvSaved::set(vec![
            ("PATH", Some(bin.path().display().to_string())),
            ("REDKU_TEST_UNAVAILABLE_PACKAGE", Some(pkg.clone())),
            ("REDKU_TEST_UNAVAILABLE_REASON", Some(REASON.to_string())),
            (
                "REDKU_TEST_AVAILABLE_PACKAGE",
                Some("redku-desktop-absent".to_string()),
            ),
            ("HOME", Some(home.path().display().to_string())),
            (
                "XDG_CONFIG_HOME",
                Some(home.path().join(".config").display().to_string()),
            ),
        ]);
        let row = |pkg: &str| -> serde_json::Value {
            let mut out: Vec<u8> = Vec::new();
            wm_list(&mut out).unwrap();
            let rows: Vec<serde_json::Value> = serde_json::from_slice(&out).unwrap();
            rows.iter()
                .find(|row| row["package"] == pkg)
                .cloned()
                .unwrap_or_else(|| panic!("provider row for {pkg} missing in {out:?}"))
        };
        let unavailable = row(&pkg);
        assert_eq!(unavailable["available"], false, "{unavailable}");
        assert_eq!(unavailable["selectable"], false, "{unavailable}");
        assert_eq!(unavailable["reason"], REASON, "{unavailable}");

        std::env::set_var("REDKU_TEST_AVAILABLE_PACKAGE", &pkg);
        let available = row(&pkg);
        assert_eq!(available["available"], true, "{available}");
        assert_eq!(available["selectable"], true, "{available}");
        assert_eq!(available["reason"], "", "{available}");
    }

    #[test]
    fn forced_dead_provider_not_active() {
        let _lock = crate::test_support::env_lock();
        let providers = redku_wm::detect::providers();
        assert!(!providers.is_empty());
        let forced = providers[0];
        let empty = crate::test_support::TempDir::new("wm-empty-path");
        let home = crate::test_support::TempDir::new("wm-home2");
        let mut pairs = vec![
            ("PATH", Some(empty.path().display().to_string())),
            ("REDKU_WM", Some(forced.to_string())),
            ("HOME", Some(home.path().display().to_string())),
            (
                "XDG_CONFIG_HOME",
                Some(home.path().join(".config").display().to_string()),
            ),
        ];
        for handle in redku_wm::detect::session_handles() {
            pairs.push((
                Box::leak(handle.to_string().into_boxed_str()),
                Some(String::new()),
            ));
        }
        let _env = EnvSaved::set(pairs);
        let mut out: Vec<u8> = Vec::new();
        wm_list(&mut out).unwrap();
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&out).unwrap();
        let row = rows
            .iter()
            .find(|row| row["name"] == forced)
            .unwrap_or_else(|| panic!("forced provider missing: {out:?}"));
        assert_eq!(
            row["active"], false,
            "dead forced provider marked active: {row}"
        );
    }

    #[test]
    fn preview_rejects_unknown_and_counts_keybinds() {
        let _lock = crate::test_support::env_lock();
        let mut out: Vec<u8> = Vec::new();
        assert!(run_wm(&["preview".to_string(), "nope".to_string()], &mut out).is_err());
        assert!(run_wm(&[], &mut out).is_err());
        let dir = crate::test_support::TempDir::new("wm-store-count");
        let store = dir.path().join("desktop.json");
        std::fs::write(
            &store,
            r#"{"desktop":{"keybinds":[1,2,3],"keybindRebinds":{"a":"b"}}}"#,
        )
        .unwrap();
        assert_eq!(store_keybind_count(&store), 4);
        std::fs::write(
            &store,
            r#"{"desktop":{"keybinds":null,"keybindRebinds":5}}"#,
        )
        .unwrap();
        assert_eq!(store_keybind_count(&store), 0);
        assert_eq!(
            store_keybind_count(Path::new("/nonexistent/desktop.json")),
            0
        );
    }
}
