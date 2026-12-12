//! Default app aliases, mirroring `doctor/reconcile_app_roles.go`:
//! saved default-app commands that name a missing alias of an
//! installed candidate are repaired to the candidate's real command,
//! through the Hub's own store save.

use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct AppAliasStatus {
    #[serde(rename = "cmd", default)]
    pub cmd: String,
    #[serde(rename = "installed", default)]
    pub installed: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct AppCandidateCatalog {
    #[serde(rename = "cmd", default)]
    pub cmd: String,
    #[serde(rename = "installed", default)]
    pub installed: bool,
    #[serde(rename = "aliases", default)]
    pub aliases: Vec<AppAliasStatus>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct AppRoleCatalog {
    #[serde(rename = "role", default)]
    pub role: String,
    #[serde(rename = "candidates", default)]
    pub candidates: Vec<AppCandidateCatalog>,
}

pub(crate) fn reconcile_default_app_aliases(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let store = format!("{}/redku/desktop.json", crate::sys::config_home());
    let raw = match std::fs::read(&store) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return super::ok_res(redku_i18n::t("no saved default app roles need repair"));
        }
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not read saved default app roles: %v",
                &[&err],
            ));
        }
    };
    let catalog = match (hooks.read_default_app_catalog)() {
        Ok(catalog) => catalog,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not inspect default app aliases: %v",
                &[&err],
            ))
            .with_fix("redku update");
        }
    };
    let (updated, changes) = match app_alias_repair_plan(&raw, &catalog) {
        Ok(plan) => plan,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not inspect saved default app roles: %v",
                &[&err],
            ))
            .with_fix("Redku Settings > Default Apps");
        }
    };
    if changes.is_empty() {
        return super::ok_res(redku_i18n::t("saved default app aliases are current"));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "saved default app commands use missing aliases: %s",
            &[&changes.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor repairs them through Redku Settings",
        ));
    }
    if let Err(err) = (hooks.save_default_app_store)(&updated) {
        return super::fail_res(redku_i18n::tf(
            "could not repair default app aliases: %v",
            &[&err],
        ))
        .with_fix("redku doctor");
    }
    super::fixed_res(redku_i18n::tf(
        "repaired default app aliases and regenerated desktop settings: %s",
        &[&changes.join(", ")],
    ))
}

/// Computes the repaired store bytes (compact, sorted like Go's map
/// marshal) and the change list. A store with no saved roles comes
/// back unchanged.
pub(crate) fn app_alias_repair_plan(
    raw: &[u8],
    catalog: &[AppRoleCatalog],
) -> Result<(Vec<u8>, Vec<String>), String> {
    let mut root = super::shell_config::parse_top_object(raw)?;
    let apps_is_empty = match root.get("desktop").and_then(Value::as_object) {
        Some(desktop) => match desktop.get("apps").and_then(Value::as_object) {
            Some(apps) => apps.is_empty(),
            None => true,
        },
        None => true,
    };
    if apps_is_empty {
        return Ok((raw.to_vec(), Vec::new()));
    }
    let roles: std::collections::HashMap<&str, &AppRoleCatalog> = catalog
        .iter()
        .map(|role| (role.role.as_str(), role))
        .collect();
    let mut changes: Vec<String> = Vec::new();
    // Collect first: the map is borrowed while apps are rewritten.
    let mut repairs: Vec<(String, String, String)> = Vec::new();
    {
        let desktop = root["desktop"].as_object().expect("checked above");
        let apps = desktop["apps"].as_object().expect("checked above");
        for (role, value) in apps {
            let Some(current) = value.as_str() else {
                continue;
            };
            if current.is_empty() {
                continue;
            }
            let Some(definition) = roles.get(role.as_str()) else {
                continue;
            };
            for candidate in &definition.candidates {
                for alias in &candidate.aliases {
                    if alias.cmd != current
                        || alias.installed
                        || !candidate.installed
                        || candidate.cmd == current
                    {
                        continue;
                    }
                    repairs.push((role.clone(), current.to_string(), candidate.cmd.clone()));
                }
            }
        }
    }
    if repairs.is_empty() {
        return Ok((raw.to_vec(), Vec::new()));
    }
    let desktop = root
        .get_mut("desktop")
        .and_then(Value::as_object_mut)
        .expect("checked");
    let apps = desktop
        .get_mut("apps")
        .and_then(Value::as_object_mut)
        .expect("checked");
    for (role, current, candidate_cmd) in &repairs {
        apps.insert(role.clone(), Value::String(candidate_cmd.clone()));
        changes.push(format!("{role}: {current} -> {candidate_cmd}"));
    }
    changes.sort();
    Ok((
        super::shell_config::canonical_json(&Value::Object(root)).into_bytes(),
        changes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Vec<AppRoleCatalog> {
        vec![AppRoleCatalog {
            role: "browser".to_string(),
            candidates: vec![AppCandidateCatalog {
                cmd: "zen-browser".to_string(),
                installed: true,
                aliases: vec![
                    AppAliasStatus {
                        cmd: "zen".to_string(),
                        installed: false,
                    },
                    AppAliasStatus {
                        cmd: "zen-browser".to_string(),
                        installed: true,
                    },
                ],
            }],
        }]
    }

    #[test]
    fn app_alias_repair_plan_cases() {
        let raw = br#"{
		"desktop": {"apps": {"browser": "zen", "terminal": "my-terminal"}},
		"other": {"kept": true}
	}"#;
        let (updated, changes) = app_alias_repair_plan(raw, &catalog()).unwrap();
        assert_eq!(changes, ["browser: zen -> zen-browser"]);
        let root: Value = serde_json::from_slice(&updated).unwrap();
        assert_eq!(root["desktop"]["apps"]["browser"], "zen-browser");
        assert_eq!(root["desktop"]["apps"]["terminal"], "my-terminal");
        assert_eq!(root["other"]["kept"], Value::Bool(true));
    }

    #[test]
    fn app_alias_repair_plan_keeps_installed_alias() {
        let raw = br#"{"desktop": {"apps": {"browser": "zen-browser"}}}"#;
        let (updated, changes) = app_alias_repair_plan(raw, &catalog()).unwrap();
        assert!(changes.is_empty());
        assert_eq!(updated, raw);
    }
}
