//! The wireless regulatory domain, mirroring
//! `doctor/reconcile_wifi_regdom.go`: with no country configured the
//! kernel stays on the worldwide default "00", which disables most
//! 5 GHz channels. Fires only on a box that has a radio yet sits on
//! domain 00.

pub(crate) fn reconcile_wifi_regdom(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !(hooks.wifi_radio_present)() {
        return super::ok_res(redku_i18n::t("this machine has no wireless device"));
    }
    let (domain, source, ok) = (hooks.wifi_regdom)();
    if !ok {
        return super::ok_res(redku_i18n::t(
            "iw is not installed, so the wireless regulatory domain cannot be read",
        ));
    }
    if domain != "00" {
        return super::ok_res(redku_i18n::tf(
            "the wireless regulatory domain is set to %s (%s)",
            &[&domain, &source],
        ));
    }
    // Domain 00 is the kernel's worldwide fallback: it keeps most
    // 5 GHz channels disabled until a country is set.
    let country = (hooks.wifi_locale_country)();
    if country.is_empty() {
        return super::warn_res(redku_i18n::t(
            "the wireless regulatory domain is unset (00), so the kernel keeps 5 GHz channels disabled, and no country could be inferred from the system locale to set one",
        ))
        .with_fix("redku-wifi-regdom set <CC>");
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "the wireless regulatory domain is unset (00), so the kernel keeps 5 GHz channels disabled; the system locale points at %s",
            &[&country],
        ))
        .with_fix(format!("redku-wifi-regdom set {country}"));
    }
    if !(hooks.wifi_regdom_helper_present)() {
        return super::warn_res(redku_i18n::tf(
            "the wireless regulatory domain is unset (00) and redku-wifi-regdom is not installed to set it from the locale country %s",
            &[&country],
        ))
        .with_fix(format!("redku-wifi-regdom set {country}"));
    }
    if let Err(err) = (hooks.set_wifi_regdom)(&country) {
        return super::warn_res(redku_i18n::tf(
            "could not set the wireless regulatory domain to %s: %v",
            &[&country, &err],
        ))
        .with_fix(format!("sudo redku-wifi-regdom set {country}"));
    }
    let (again, _source, ok) = (hooks.wifi_regdom)();
    if ok && again != "00" {
        return super::fixed_res(redku_i18n::tf(
            "set the wireless regulatory domain to %s from the system locale, so the kernel enables 5 GHz channels again",
            &[&again],
        ));
    }
    super::warn_res(redku_i18n::tf(
        "tried to set the wireless regulatory domain to %s from the system locale but it is still unset (00)",
        &[&country],
    ))
    .with_fix(format!("redku-wifi-regdom set {country}"))
}

/// Whether the box has any wireless interface, from the per-device
/// `wireless/` directory the kernel exposes in sysfs for a wiphy.
pub(crate) fn wifi_radio_present() -> bool {
    !super::conflicting_files::glob_paths("/sys/class/net/*/wireless").is_empty()
}

/// The effective regulatory domain (a two-letter code or the
/// worldwide "00") and where it came from. Asks the
/// redku-wifi-regdom helper first; when absent it parses the first
/// `country XX` line of `iw reg get`. ok is false only when neither
/// can answer.
pub(crate) fn wifi_regdom() -> (String, String, bool) {
    if crate::sys::look_path("redku-wifi-regdom").is_some() {
        if let Ok(out) = crate::sys::run_out("redku-wifi-regdom", &["get"]) {
            let fields: Vec<&str> = out.split_whitespace().collect();
            if fields.len() >= 2 {
                return (fields[0].to_string(), fields[1].to_string(), true);
            }
            if fields.len() == 1 {
                return (fields[0].to_string(), "unset".to_string(), true);
            }
        }
    }
    if crate::sys::look_path("iw").is_none() {
        return (String::new(), String::new(), false);
    }
    match crate::sys::run_out("iw", &["reg", "get"]) {
        Ok(out) => (iw_reg_country(&out), "driver".to_string(), true),
        Err(_) => ("00".to_string(), "unset".to_string(), true),
    }
}

pub(crate) fn set_wifi_regdom(country: &str) -> Result<(), String> {
    crate::sys::sudo(&["redku-wifi-regdom", "set", country])
}

pub(crate) fn wifi_regdom_helper_present() -> bool {
    crate::sys::look_path("redku-wifi-regdom").is_some()
}

/// The two-letter domain from the first `country XX:` line of
/// `iw reg get` output, "00" when the block reports the worldwide
/// default. Pure.
pub(crate) fn iw_reg_country(out: &str) -> String {
    for line in out.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("country ") else {
            continue;
        };
        let cc = rest.split([' ', ':']).next().unwrap_or("");
        if cc.is_empty() {
            return "00".to_string();
        }
        return cc.to_string();
    }
    "00".to_string()
}

/// A candidate two-letter country from the LANG line of
/// /etc/locale.conf, "" when none can be read.
pub(crate) fn wifi_locale_country() -> String {
    country_from_locale(&super::report::read_file_safe("/etc/locale.conf"))
}

/// The region out of the LANG line of a locale.conf body
/// (en_US.UTF-8 -> US). "" when there is no LANG, it carries no
/// region, or the region is not two letters. Pure.
pub(crate) fn country_from_locale(conf: &str) -> String {
    for line in conf.lines() {
        let trimmed = line.trim();
        let Some(value) = trimmed.strip_prefix("LANG=") else {
            continue;
        };
        let value = value.trim_matches(['"', '\'']);
        let Some(underscore) = value.find('_') else {
            return String::new();
        };
        let region = &value[underscore + 1..];
        let region = region.split(['.', '@']).next().unwrap_or("");
        if region.len() != 2 {
            return String::new();
        }
        return region.to_uppercase();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn iw_reg_country_cases() {
        assert_eq!(iw_reg_country("country US: DFS-FCC\n\tchannels\n"), "US");
        assert_eq!(iw_reg_country("country 00: DFS-UNSET\n"), "00");
        assert_eq!(iw_reg_country("nothing here\n"), "00");
        assert_eq!(iw_reg_country("country : weird\n"), "00");
    }

    #[test]
    fn country_from_locale_cases() {
        assert_eq!(country_from_locale("LANG=en_US.UTF-8\n"), "US");
        assert_eq!(country_from_locale("LANG=de_DE.UTF-8\n"), "DE");
        assert_eq!(country_from_locale("LANG=C.UTF-8\n"), "");
        assert_eq!(country_from_locale("LANG=en\n"), "");
        assert_eq!(country_from_locale("LC_ALL=C\n"), "");
        assert_eq!(country_from_locale("LANG=\"fr_FR.UTF-8\"\n"), "FR");
    }

    fn regdom_hooks(
        radio: bool,
        domain: &str,
        country: &str,
        helper: bool,
        after: Option<&str>,
    ) -> super::super::Hooks {
        let domain = domain.to_string();
        let country = country.to_string();
        let reads = Rc::new(Cell::new(0));
        let reads_read = reads.clone();
        let after = after.map(|s| s.to_string());
        super::super::Hooks {
            wifi_radio_present: Rc::new(move || radio),
            wifi_regdom: Rc::new(move || {
                reads_read.set(reads_read.get() + 1);
                if reads_read.get() > 1 {
                    if let Some(after) = &after {
                        return (after.clone(), "configured".to_string(), true);
                    }
                }
                (domain.clone(), "unset".to_string(), true)
            }),
            wifi_locale_country: Rc::new(move || country.clone()),
            wifi_regdom_helper_present: Rc::new(move || helper),
            set_wifi_regdom: Rc::new(|_| Ok(())),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn wifi_regdom_cases() {
        // No radio: quiet.
        let hooks = regdom_hooks(false, "00", "US", true, None);
        let result = reconcile_wifi_regdom(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Already on a real country.
        let hooks = regdom_hooks(true, "DE", "DE", true, None);
        let result = reconcile_wifi_regdom(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("DE"), "{result:?}");

        // Unset, no country inferable: warn.
        let hooks = regdom_hooks(true, "00", "", true, None);
        let result = reconcile_wifi_regdom(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");

        // Unset with a locale country: check-only would-fix, apply fixes.
        let hooks = regdom_hooks(true, "00", "US", true, Some("US"));
        let result = reconcile_wifi_regdom(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let hooks = regdom_hooks(true, "00", "US", true, Some("US"));
        let result = reconcile_wifi_regdom(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");

        // Helper absent: warn.
        let hooks = regdom_hooks(true, "00", "US", false, None);
        let result = reconcile_wifi_regdom(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("not installed"), "{result:?}");
    }
}
