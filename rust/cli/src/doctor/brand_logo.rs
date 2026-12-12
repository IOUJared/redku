//! The brand mark image, mirroring `reconcileBrandLogo` in
//! `doctor/doctor.go`: brand.json's markImage override wins over
//! the text seal everywhere in system chrome, but a moved, deleted,
//! or unreadable image leaves every branded surface with an empty
//! mark. Clear the override so the mark falls back to the text
//! seal, keeping the user's name and tint pick.

use serde_json::Value;

/// Lifts the markImage override out of a brand.json body. False
/// when the file does not parse, so a garbled brand leaves the
/// reconciler nothing to defend.
pub(crate) fn brand_mark_image(raw: &[u8]) -> Option<String> {
    let parsed: Value = serde_json::from_slice(raw).ok()?;
    parsed
        .get("markImage")
        .and_then(Value::as_str)
        .map(|value| value.to_string())
}

/// Blanks markImage in a brand.json body while preserving every
/// other field (markText / markTint / name), so a dangling image
/// override falls back to the text seal.
pub(crate) fn clear_brand_image(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut doc = super::shell_config::parse_top_object(raw)?;
    doc.insert("markImage".to_string(), Value::String(String::new()));
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(doc));
    text.push('\n');
    Ok(text.into_bytes())
}

/// Resolves a markImage the way the shell does before loading it:
/// drop a file:// scheme, then expand a leading ~ to the home dir.
pub(crate) fn expand_brand_image(path: &str) -> String {
    super::fastfetch::expand_tilde(path.strip_prefix("file://").unwrap_or(path))
}

/// Can the shell actually load this mark image? Open (catches a
/// missing or permission-locked file) and reject a directory,
/// matching the only two ways QML's Image comes up empty on a set
/// source.
pub(crate) fn brand_image_usable(path: &str) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    file.metadata().map(|info| !info.is_dir()).unwrap_or(false)
}

pub(crate) fn reconcile_brand_logo(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let path = format!("{}/redku/brand.json", crate::sys::config_home());
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(_) => {
            return super::ok_res(redku_i18n::t(
                "no brand override yet (seeded on first shell run)",
            ));
        }
    };
    let Some(img) = brand_mark_image(&raw) else {
        return super::ok_res(redku_i18n::t("brand mark uses the text seal"));
    };
    if img.is_empty() {
        return super::ok_res(redku_i18n::t("brand mark uses the text seal"));
    }
    let resolved = expand_brand_image(&img);
    if brand_image_usable(&resolved) {
        return super::ok_res(redku_i18n::tf(
            "brand mark image resolves (%s)",
            &[&resolved],
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "brand mark image missing or unreadable (%s); the mark renders empty",
            &[&resolved],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor clears it back to the text seal",
        ));
    }
    let cleared = match clear_brand_image(&raw) {
        Ok(cleared) => cleared,
        Err(err) => {
            return super::fail_res(redku_i18n::tf("could not rewrite brand.json: %v", &[&err]))
                .with_fix(redku_i18n::tf("delete %s to re-seed it", &[&path]));
        }
    };
    if let Err(result) = super::shell_config::rewrite_shell_json(&path, &cleared) {
        return result;
    }
    super::fixed_res(redku_i18n::tf(
        "cleared the broken brand image (%s); the mark falls back to the text seal",
        &[&img],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    fn brand_home(
        body: &str,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        std::path::PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("brand-home");
        let config = home.join(".config");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
        ]);
        let dir = config.join("redku");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("brand.json");
        std::fs::write(&path, body).unwrap();
        (lock, guard, path)
    }

    #[test]
    fn brand_logo_clears_dangling_image() {
        let (_lock, _guard, path) = brand_home(
            r#"{"markText":"力","markImage":"/nonexistent/mark.png","markTint":true,"name":"Redku"}"#,
        );
        let hooks = super::super::Hooks::default();
        let result = reconcile_brand_logo(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_brand_logo(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["markImage"], "");
        assert_eq!(parsed["markText"], "力");
        assert_eq!(parsed["markTint"], Value::Bool(true));
        assert_eq!(parsed["name"], "Redku");
        let result = reconcile_brand_logo(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn brand_logo_usable_image_is_ok() {
        let (_lock, _guard, path) = brand_home(r#"{"markImage":""}"#);
        let hooks = super::super::Hooks::default();
        let result = reconcile_brand_logo(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        let _ = path;
    }

    #[test]
    fn brand_logo_file_url_and_tilde_expand() {
        let (_lock, _guard, _path) = brand_home(r#"{"markImage":"file:///nonexistent/x.png"}"#);
        assert_eq!(
            expand_brand_image("file:///nonexistent/x.png"),
            "/nonexistent/x.png"
        );
        assert!(expand_brand_image("~/mark.png").ends_with("mark.png"));
        let hooks = super::super::Hooks::default();
        let result = reconcile_brand_logo(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
    }
}
