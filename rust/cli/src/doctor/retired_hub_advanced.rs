//! The retired Hub Advanced switch, mirroring
//! `doctor/reconcile_retired_hub_advanced.go`: the global toggle left
//! with the old Hub, so its `advanced` value under hub.toml's `[ui]`
//! table has no reader. Drop that line and keep every other byte.
//! Idempotent: a hub.toml without it is untouched.

pub(crate) fn reconcile_retired_hub_advanced(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let path = format!("{}/redku/hub.toml", crate::sys::config_home());
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(_) => return super::ok_res(redku_i18n::t("no hub.toml yet")),
    };
    let (out, changed) = strip_hub_advanced(&raw);
    if !changed {
        return super::ok_res(redku_i18n::t("hub.toml carries no retired Advanced switch"));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "hub.toml still carries the retired Advanced switch",
        ))
        .with_fix(redku_i18n::t("redku doctor drops it in place"));
    }
    match super::desktop_store::write_store(&path, &out) {
        Ok(()) => super::fixed_res(redku_i18n::t(
            "dropped the retired Advanced switch from hub.toml",
        )),
        Err(err) => super::warn_res(redku_i18n::tf("could not write hub.toml: %v", &[&err])),
    }
}

/// Removes the `advanced = ...` key line from the `[ui]` table, the
/// only place the Hub ever wrote it.
fn strip_hub_advanced(raw: &[u8]) -> (Vec<u8>, bool) {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    let mut table = String::new();
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            table = trimmed
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .to_string();
        } else if table == "ui" && is_toml_key(trimmed, "advanced") {
            changed = true;
            continue;
        }
        out.push_str(line);
    }
    (out.into_bytes(), changed)
}

/// Whether a trimmed TOML line assigns the bare key.
fn is_toml_key(line: &str, key: &str) -> bool {
    match line.strip_prefix(key) {
        Some(rest) => rest.trim_start_matches([' ', '\t']).starts_with('='),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ui_advanced_only() {
        let raw = b"[ui]\n  section = \"displays\"\n  advanced = \"1\"\n  update_interval = \"daily\"\n\n[other]\nadvanced = \"keep\"\n";
        let (out, changed) = strip_hub_advanced(raw);
        assert!(changed);
        assert_eq!(
            String::from_utf8_lossy(&out),
            "[ui]\n  section = \"displays\"\n  update_interval = \"daily\"\n\n[other]\nadvanced = \"keep\"\n"
        );
    }

    #[test]
    fn spacing_variants_and_idempotence() {
        let (out, changed) = strip_hub_advanced(b"[ui]\nadvanced= \"0\"\nother = 1\n");
        assert!(changed);
        assert_eq!(String::from_utf8_lossy(&out), "[ui]\nother = 1\n");
        let (_, again) = strip_hub_advanced(&out);
        assert!(!again);
        let (_, none) = strip_hub_advanced(b"[ui]\nsection = \"x\"\n");
        assert!(!none);
    }
}
