//! The Zen browser policy, mirroring `doctor/reconcile_zen.go`: the
//! base Redku Zen policy (embedded, a Firefox enterprise
//! policies.json) is merged into every Zen install's
//! distribution/policies.json, so the packager's own keys survive.
//! No-op when Zen is absent. The theme extension entry is added
//! only when its signed xpi is present.

use std::path::PathBuf;

const ZEN_POLICIES: &str = include_str!("../../../../ryoku/cli/internal/doctor/zen_policies.json");

pub(crate) fn reconcile_zen_policy(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    reconcile_zen_into(&zen_install_roots(), check_only, hooks)
}

/// The policy to write. Without the signed theme xpi it is the
/// embedded payload verbatim (trimmed); with it, the Redku
/// palette-follow extension is added from that local file.
pub(crate) fn zen_policy_bytes(hooks: &super::Hooks) -> Vec<u8> {
    let base = ZEN_POLICIES.trim().to_string();
    let xpi = (hooks.zen_theme_xpi)();
    if !crate::sys::exists(&xpi) {
        return base.into_bytes();
    }
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&base) else {
        return base.into_bytes();
    };
    let Some(policies) = doc.get_mut("policies").and_then(|v| v.as_object_mut()) else {
        return base.into_bytes();
    };
    let extensions = policies
        .entry("ExtensionSettings".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !extensions.is_object() {
        *extensions = serde_json::Value::Object(serde_json::Map::new());
    }
    extensions.as_object_mut().expect("object").insert(
        "ryoku-theme@ryoku.arch".to_string(),
        serde_json::json!({
            "installation_mode": "normal_installed",
            "install_url": format!("file://{xpi}"),
        }),
    );
    super::shell_config::marshal_indent_sorted(&doc).into_bytes()
}

/// The directories a Zen install may live under. The policy belongs
/// in <root>/distribution/policies.json.
pub(crate) fn zen_install_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = vec![
        PathBuf::from("/usr/lib/zen-browser"),
        PathBuf::from("/usr/lib64/zen-browser"),
        PathBuf::from("/opt/zen-browser-bin"),
        PathBuf::from("/opt/zen"),
    ];
    let home = super::paths::home_dir();
    if !home.is_empty() {
        roots.push(PathBuf::from(home).join(".local/opt/zen"));
    }
    for name in ["zen", "zen-browser", "zen-bin"] {
        if let Some(found) = crate::sys::look_path(name) {
            if let Ok(real) = std::fs::canonicalize(&found) {
                roots.push(real.parent().map(|p| p.to_path_buf()).unwrap_or_default());
            }
        }
    }
    roots
}

pub(crate) fn reconcile_zen_into(
    roots: &[PathBuf],
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let want = zen_policy_bytes(hooks);
    let mut present: Vec<String> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut did: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for root in roots {
        if root.as_os_str().is_empty() || !seen.insert(root.clone()) {
            continue;
        }
        if !crate::sys::exists(&root.join("application.ini").to_string_lossy()) {
            continue;
        }
        present.push(root.to_string_lossy().into_owned());
        let dst = root.join("distribution/policies.json");
        let cur = std::fs::read(&dst).unwrap_or_default();
        let merged = match merge_zen_policy(&cur, &want) {
            Ok(merged) => merged,
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "could not merge the Zen policy at %s: %v",
                    &[&dst.to_string_lossy(), &err],
                ))
                .with_fix(redku_i18n::t("redku doctor"));
            }
        };
        if cur.trim_ascii() == merged.trim_ascii() {
            continue;
        }
        if check_only {
            pending.push(root.to_string_lossy().into_owned());
            continue;
        }
        let mut body = merged;
        body.push(b'\n');
        if let Err(err) = write_zen_policy(&dst, &body) {
            return super::fail_res(redku_i18n::tf(
                "could not write the Zen policy at %s: %v",
                &[&dst.to_string_lossy(), &err],
            ))
            .with_fix(redku_i18n::t("redku doctor"));
        }
        did.push(root.to_string_lossy().into_owned());
    }
    if present.is_empty() {
        return super::ok_res(redku_i18n::t("Zen not installed"));
    }
    if check_only && !pending.is_empty() {
        return super::would_res(redku_i18n::tf(
            "apply the Redku Zen policy in: %s",
            &[&pending.join(", ")],
        ));
    }
    if !did.is_empty() {
        return super::fixed_res(redku_i18n::tf(
            "applied the Redku Zen policy in: %s",
            &[&did.join(", ")],
        ));
    }
    super::ok_res(redku_i18n::t("Zen policy up to date"))
}

/// Lands the policy as the user when the install dir is theirs, and
/// through sudo when it is a package's under /opt or /usr.
fn write_zen_policy(dst: &std::path::Path, body: &[u8]) -> Result<(), String> {
    let dir = dst.parent().unwrap_or(std::path::Path::new("."));
    match std::fs::create_dir_all(dir) {
        Ok(()) => match std::fs::write(dst, body) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {}
            Err(err) => return Err(err.to_string()),
        },
        Err(err) if err.kind() != std::io::ErrorKind::PermissionDenied => {
            return Err(err.to_string());
        }
        Err(_) => {}
    }
    crate::sys::sudo(&["install", "-d", "-m", "0755", &dir.to_string_lossy()])?;
    crate::sys::write_root_file(
        &dst.to_string_lossy(),
        &String::from_utf8_lossy(body),
        "0644",
    )
}

/// Folds the Redku policy (want) onto whatever policies.json the Zen
/// package already ships (existing), so keys the packager set
/// survive. Nested objects merge key by key; a scalar Redku sets
/// wins for the keys it names. An empty or unparseable existing
/// file starts from an empty base. Output is stable (indented,
/// sorted keys) so a second run is a no-op.
pub(crate) fn merge_zen_policy(existing: &[u8], want: &[u8]) -> Result<Vec<u8>, String> {
    let mut base: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let trimmed = trim_ascii(existing);
    if !trimmed.is_empty() {
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_slice::<serde_json::Value>(trimmed)
        {
            base = map;
        }
    }
    let overlay: serde_json::Map<String, serde_json::Value> =
        match serde_json::from_slice(trim_ascii(want)) {
            Ok(serde_json::Value::Object(map)) => map,
            Ok(_) => serde_json::Map::new(),
            Err(err) => return Err(err.to_string()),
        };
    super::desktop_store::deep_merge(&mut base, &overlay);
    Ok(super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(base)).into_bytes())
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::temp_dir;
    use std::rc::Rc;

    fn zen_root(policies: Option<&str>) -> PathBuf {
        let root = temp_dir("zen-root");
        std::fs::write(root.join("application.ini"), "").unwrap();
        if let Some(body) = policies {
            std::fs::create_dir_all(root.join("distribution")).unwrap();
            std::fs::write(root.join("distribution/policies.json"), body).unwrap();
        }
        root
    }

    #[test]
    fn reconcile_zen_merges_and_is_idempotent() {
        let root = zen_root(Some(
            r#"{"policies":{"PackagerKey":true,"DisableTelemetry":false}}"#,
        ));
        let hooks = super::super::Hooks {
            zen_theme_xpi: Rc::new(|| "/nonexistent/ryoku-theme.xpi".to_string()),
            ..super::super::Hooks::default()
        };
        let result = reconcile_zen_into(std::slice::from_ref(&root), true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(
            !root.join("distribution/policies.json").exists()
                || std::fs::read_to_string(root.join("distribution/policies.json"))
                    .unwrap()
                    .contains("PackagerKey")
        );

        let result = reconcile_zen_into(std::slice::from_ref(&root), false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let written = std::fs::read_to_string(root.join("distribution/policies.json")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(
            parsed["policies"]["PackagerKey"], true,
            "packager key must survive"
        );
        assert_eq!(
            parsed["policies"]["DisableTelemetry"], true,
            "Redku scalar wins"
        );

        let result = reconcile_zen_into(std::slice::from_ref(&root), false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn reconcile_zen_absent_is_ok() {
        let hooks = super::super::Hooks::default();
        let result = reconcile_zen_into(&[], false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("not installed"), "{result:?}");
    }

    #[test]
    fn zen_policy_theme_extension_when_xpi_present() {
        let dir = temp_dir("zen-xpi");
        let xpi = dir.join("ryoku-theme.xpi");
        std::fs::write(&xpi, "fake").unwrap();
        let hooks = super::super::Hooks {
            zen_theme_xpi: Rc::new({
                let xpi = xpi.to_string_lossy().into_owned();
                move || xpi.clone()
            }),
            ..super::super::Hooks::default()
        };
        let bytes = zen_policy_bytes(&hooks);
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let ext = &parsed["policies"]["ExtensionSettings"]["ryoku-theme@ryoku.arch"];
        assert_eq!(ext["installation_mode"], "normal_installed");
        assert_eq!(ext["install_url"], format!("file://{}", xpi.display()));
    }

    #[test]
    fn merge_zen_policy_unparseable_existing_starts_empty() {
        let merged = merge_zen_policy(b"not json", ZEN_POLICIES.as_bytes()).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&merged).unwrap();
        assert_eq!(parsed["policies"]["DisableTelemetry"], true);
    }
}
