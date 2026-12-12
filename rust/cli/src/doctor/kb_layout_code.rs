//! The keyboard layout code reconciler, mirroring
//! `doctor/reconcile_kb_layout_code.go`: the neutral store must
//! hold xkb codes ("us", "fr", "fr,us"), not the human description
//! ("English (US)") an older writer seeded. Each comma element is
//! resolved against the xkb rules base; a value that is neither a
//! code nor a known description is left in place and reported.

use std::path::PathBuf;

use crate::keyboard::xkbrules::XkbCatalog;

use super::keymap::hypr_get_kb_layout;

/// The resolution of a stored layout and variant against the
/// rules base: the corrected strings, and the descriptions
/// nothing could resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KbCodePlan {
    pub layout_old: String,
    pub layout_new: String,
    pub variant_old: String,
    pub variant_new: String,
    pub unresolved: Vec<String>,
}

impl KbCodePlan {
    pub(crate) fn changed(&self) -> bool {
        self.layout_old != self.layout_new || self.variant_old != self.variant_new
    }

    /// True when the store already holds codes: nothing changed
    /// and nothing was left unresolved.
    pub(crate) fn clean(&self) -> bool {
        !self.changed() && self.unresolved.is_empty()
    }
}

/// Resolves each comma element of the layout and the variant. A
/// code is kept, a description becomes its code, anything else is
/// kept in place and recorded as unresolved. Variants are matched
/// within the layout code at the same position.
pub(crate) fn plan_kb_codes(
    layout: &str,
    has_layout: bool,
    variant: &str,
    has_variant: bool,
    catalog: &XkbCatalog,
) -> KbCodePlan {
    let mut plan = KbCodePlan {
        layout_old: layout.to_string(),
        layout_new: layout.to_string(),
        variant_old: variant.to_string(),
        variant_new: variant.to_string(),
        unresolved: Vec::new(),
    };

    let mut layout_codes: Vec<String> = Vec::new();
    if has_layout {
        let mut out: Vec<String> = Vec::new();
        for raw in layout.split(',') {
            let el = raw.trim();
            let resolved = if el.is_empty() || catalog.is_layout(el) {
                el.to_string()
            } else if let Some(code) = catalog.layout_by_name(el) {
                code
            } else {
                plan.unresolved.push(el.to_string());
                el.to_string()
            };
            out.push(resolved.clone());
            layout_codes.push(resolved);
        }
        plan.layout_new = out.join(",");
    }

    if has_variant {
        let mut out: Vec<String> = Vec::new();
        for (i, raw) in variant.split(',').enumerate() {
            let el = raw.trim();
            let lay = layout_codes.get(i).cloned().unwrap_or_default();
            let resolved = if el.is_empty() || (!lay.is_empty() && catalog.is_variant(&lay, el)) {
                el.to_string()
            } else if !lay.is_empty() {
                match catalog.variant_by_name(&lay, el) {
                    Some(code) => code,
                    None => {
                        plan.unresolved.push(el.to_string());
                        el.to_string()
                    }
                }
            } else {
                plan.unresolved.push(el.to_string());
                el.to_string()
            };
            out.push(resolved);
        }
        plan.variant_new = out.join(",");
    }
    plan
}

/// Pulls desktop.input.kbVariant out of the neutral store.
fn hypr_get_kb_variant(raw: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(raw).ok()?;
    doc.get("desktop")?
        .get("input")?
        .get("kbVariant")?
        .as_str()
        .map(str::to_string)
}

/// Writes the resolved layout and variant back into the store,
/// touching only the keys the plan actually changed.
fn rewrite_input_codes(raw: &str, plan: &KbCodePlan) -> Result<String, String> {
    let mut doc: serde_json::Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let obj = doc.as_object_mut().ok_or("store is not an object")?;
    let desktop = obj
        .entry("desktop")
        .or_insert_with(|| serde_json::json!({}));
    let desktop_obj = desktop.as_object_mut().ok_or("desktop is not an object")?;
    let input = desktop_obj
        .entry("input")
        .or_insert_with(|| serde_json::json!({}));
    let input_obj = input.as_object_mut().ok_or("input is not an object")?;
    if plan.layout_old != plan.layout_new {
        input_obj.insert(
            "kbLayout".to_string(),
            serde_json::Value::String(plan.layout_new.clone()),
        );
    }
    if plan.variant_old != plan.variant_new {
        input_obj.insert(
            "kbVariant".to_string(),
            serde_json::Value::String(plan.variant_new.clone()),
        );
    }
    Ok(super::shell_config::marshal_indent_sorted(&doc))
}

fn kb_drift_would(plan: &KbCodePlan) -> super::RecResult {
    let layout_changed = plan.layout_old != plan.layout_new;
    let variant_changed = plan.variant_old != plan.variant_new;
    match (layout_changed, variant_changed) {
        (true, true) => super::would_res(redku_i18n::tf(
            "the keyboard layout %q and style %q are saved as names, not the xkb codes %q and %q the compositor needs",
            &[
                &plan.layout_old,
                &plan.variant_old,
                &plan.layout_new,
                &plan.variant_new,
            ],
        )),
        (false, true) => super::would_res(redku_i18n::tf(
            "the layout style is saved as its name %q, not the xkb variant code %q the compositor needs",
            &[&plan.variant_old, &plan.variant_new],
        )),
        _ => super::would_res(redku_i18n::tf(
            "the keyboard layout is saved as its name %q, not the xkb code %q the compositor needs",
            &[&plan.layout_old, &plan.layout_new],
        )),
    }
}

fn kb_drift_fixed(plan: &KbCodePlan) -> super::RecResult {
    let layout_changed = plan.layout_old != plan.layout_new;
    let variant_changed = plan.variant_old != plan.variant_new;
    match (layout_changed, variant_changed) {
        (true, true) => super::fixed_res(redku_i18n::tf(
            "the keyboard layout and style were saved as names %q and %q; set them to the xkb codes %q and %q",
            &[
                &plan.layout_old,
                &plan.variant_old,
                &plan.layout_new,
                &plan.variant_new,
            ],
        )),
        (false, true) => super::fixed_res(redku_i18n::tf(
            "the layout style was saved as its name %q; set it to the xkb variant code %q",
            &[&plan.variant_old, &plan.variant_new],
        )),
        _ => super::fixed_res(redku_i18n::tf(
            "the keyboard layout was saved as its name %q; set it to the xkb code %q",
            &[&plan.layout_old, &plan.layout_new],
        )),
    }
}

pub(crate) fn reconcile_kb_layout_code(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let store = PathBuf::from(crate::sys::config_home()).join("redku/desktop.json");
    let catalog = XkbCatalog::load();
    reconcile_kb_layout_code_with(check_only, &store, &catalog)
}

fn reconcile_kb_layout_code_with(
    check_only: bool,
    store: &std::path::Path,
    catalog: &XkbCatalog,
) -> super::RecResult {
    let raw = super::report::read_file_safe(&store.to_string_lossy());
    let layout = hypr_get_kb_layout(&raw).unwrap_or_default();
    let has_layout = hypr_get_kb_layout(&raw).is_some();
    let variant = hypr_get_kb_variant(&raw).unwrap_or_default();
    let has_variant = hypr_get_kb_variant(&raw).is_some();
    if layout.trim().is_empty() && variant.trim().is_empty() {
        return super::ok_res(redku_i18n::t("no session keyboard layout recorded yet"));
    }
    if catalog.empty() {
        return super::ok_res(redku_i18n::t(
            "keyboard layout could not be checked against the xkb rules base",
        ));
    }

    let plan = plan_kb_codes(&layout, has_layout, &variant, has_variant, catalog);
    if plan.clean() {
        return super::ok_res(redku_i18n::tf(
            "keyboard layout %q is stored as an xkb code",
            &[&layout],
        ));
    }
    // Nothing resolves: leave it and say what it is.
    if !plan.changed() {
        return super::warn_res(redku_i18n::tf(
            "the keyboard layout %q is not an xkb code and no name in the rules base matches it, so it was left unchanged",
            &[&plan.unresolved.join(", ")],
        ));
    }

    if check_only {
        let mut result = kb_drift_would(&plan);
        if !plan.unresolved.is_empty() {
            result = super::would_res(redku_i18n::tf(
                "some keyboard layout names resolve to xkb codes, but %q matches no code or name in the rules base and is left as is",
                &[&plan.unresolved.join(", ")],
            ));
        }
        return result.with_fix(redku_i18n::t("redku doctor"));
    }

    let fixed = match rewrite_input_codes(&raw, &plan) {
        Ok(fixed) => fixed,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not update the keyboard layout in desktop settings: %v",
                &[&err],
            ))
        }
    };
    if let Err(err) = super::desktop_store::write_store(&store.to_string_lossy(), fixed.as_bytes())
    {
        return super::fail_res(redku_i18n::tf(
            "could not save the corrected keyboard layout: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::t("redku doctor"));
    }
    // Re-author the active provider's config from the corrected store.
    let _ = redku_wm::Client::open().apply(&store.to_string_lossy());
    if !plan.unresolved.is_empty() {
        return super::warn_res(redku_i18n::tf(
            "set the keyboard layout names that resolve to xkb codes, but left %q unchanged: no code or name in the rules base matches it",
            &[&plan.unresolved.join(", ")],
        ));
    }
    kb_drift_fixed(&plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_catalog() -> (std::path::PathBuf, XkbCatalog) {
        let dir = crate::sys::testenv::temp_dir("kbc-rules");
        let path = dir.join("base.lst");
        std::fs::write(
            &path,
            "! layout\n  us              English (US)\n  fr              French\n  de              German\n\n! variant\n  azerty          fr: French (AZERTY)\n",
        )
        .unwrap();
        let owned = path.to_string_lossy().into_owned();
        (dir, XkbCatalog::load_at(&[&owned]))
    }

    fn write_store(dir: &std::path::Path, layout: &str, variant: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let store = dir.join("desktop.json");
        let body = serde_json::json!({
            "desktop": {
                "input": {"kbLayout": layout, "kbVariant": variant, "numlockByDefault": false},
                "cursor": {"theme": "Bibata"},
            }
        });
        std::fs::write(&store, body.to_string()).unwrap();
        store
    }

    #[test]
    fn label_reported() {
        let (dir, catalog) = fixture_catalog();
        let store = write_store(&dir, "English (US)", "");
        let result = reconcile_kb_layout_code_with(true, &store, &catalog);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        for want in ["English (US)", "us"] {
            assert!(result.detail.contains(want), "{result:?}");
        }
    }

    #[test]
    fn already_code_is_clean() {
        let (dir, catalog) = fixture_catalog();
        let store = write_store(&dir, "us", "");
        let result = reconcile_kb_layout_code_with(true, &store, &catalog);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn family_resolves_each_element() {
        let (_dir, catalog) = fixture_catalog();
        let plan = plan_kb_codes("English (US),French", true, "", false, &catalog);
        assert_eq!(plan.layout_new, "us,fr");
        assert!(plan.unresolved.is_empty());
    }

    #[test]
    fn unresolvable_left_alone() {
        let (dir, catalog) = fixture_catalog();
        let store = write_store(&dir, "Klingon (pIqaD)", "");
        let result = reconcile_kb_layout_code_with(true, &store, &catalog);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("Klingon (pIqaD)"), "{result:?}");
        let plan = plan_kb_codes("Klingon (pIqaD)", true, "", false, &catalog);
        assert!(!plan.changed());
    }

    #[test]
    fn rewrite_leaves_other_keys_alone() {
        let (_dir, catalog) = fixture_catalog();
        let raw = r#"{"desktop":{"input":{"kbLayout":"English (US)","kbVariant":"","numlockByDefault":false},"cursor":{"theme":"Bibata"}}}"#;
        let plan = plan_kb_codes("English (US)", true, "", true, &catalog);
        let out = rewrite_input_codes(raw, &plan).unwrap();
        assert_eq!(hypr_get_kb_layout(&out).as_deref(), Some("us"));
        for keep in [r#""kbVariant""#, r#""numlockByDefault""#, r#""Bibata""#] {
            assert!(out.contains(keep), "repair dropped {keep}: {out}");
        }
    }

    #[test]
    fn variant_name_resolves_within_layout() {
        let (_dir, catalog) = fixture_catalog();
        let plan = plan_kb_codes("fr", true, "French (AZERTY)", true, &catalog);
        assert_eq!(plan.variant_new, "azerty");
        assert!(plan.unresolved.is_empty(), "{plan:?}");
    }
}
