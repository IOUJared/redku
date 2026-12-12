//! Wi-Fi profiles pinned to one access point, mirroring
//! `doctor/reconcile_wifi_bssid_pin.go`: the Hub used to join a
//! band-picked network through its BSSID, writing
//! 802-11-wireless.bssid into the saved profile. A BSSID-pinned
//! profile can never roam. This drops the pin; the band stays.

/// One saved Wi-Fi profile and the AP it is stuck to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinnedBssidProfile {
    pub name: String,
    pub bssid: String,
}

/// The Wi-Fi profiles and their bssid pins.
pub(crate) fn list_pinned_bssid_profiles() -> Result<Vec<PinnedBssidProfile>, String> {
    let names = crate::sys::run_out("nmcli", &["-t", "-f", "NAME,TYPE", "connection", "show"])?;
    let mut pinned = Vec::new();
    for line in names.lines() {
        let fields = terse_fields(line);
        if fields.len() < 2 || fields[1] != "802-11-wireless" || fields[0].is_empty() {
            continue;
        }
        let Ok(bssid) = crate::sys::run_out(
            "nmcli",
            &[
                "-g",
                "802-11-wireless.bssid",
                "connection",
                "show",
                &fields[0],
            ],
        ) else {
            continue;
        };
        let bssid = bssid.trim().to_string();
        if !bssid.is_empty() {
            pinned.push(PinnedBssidProfile {
                name: fields[0].clone(),
                bssid,
            });
        }
    }
    Ok(pinned)
}

/// Splits one `-t` nmcli line on unescaped colons, undoing the
/// `\:` and `\\` escaping nmcli applies inside values.
pub(crate) fn terse_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(&next) = chars.peek() {
                    if next == ':' || next == '\\' {
                        current.push(chars.next().unwrap());
                        continue;
                    }
                }
                current.push(c);
            }
            ':' => {
                fields.push(std::mem::take(&mut current));
            }
            other => current.push(other),
        }
    }
    fields.push(current);
    fields
}

/// Drops the AP pin from one profile. nmcli's modify clears a
/// string property with an empty value; the band (if any) stays.
pub(crate) fn unpin_bssid_profile(name: &str) -> Result<(), String> {
    crate::sys::sudo(&[
        "nmcli",
        "connection",
        "modify",
        name,
        "802-11-wireless.bssid",
        "",
    ])
}

/// Turns the observed pins into a result. Pure apart from the unpin
/// callback.
pub(crate) fn plan_wifi_bssid_pins(
    pinned: &[PinnedBssidProfile],
    err: Option<&str>,
    check_only: bool,
    unpin: &dyn Fn(&str) -> Result<(), String>,
) -> super::RecResult {
    if let Some(err) = err {
        return super::warn_res(redku_i18n::tf(
            "could not read the Wi-Fi profiles; leaving any access-point pin alone: %v",
            &[&err],
        ));
    }
    if pinned.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no Wi-Fi profile is pinned to one access point",
        ));
    }
    let joined = pinned
        .iter()
        .map(|profile| profile.name.clone())
        .collect::<Vec<_>>()
        .join(", ");
    if check_only {
        return super::would_res(redku_i18n::tf(
            "%d Wi-Fi profile(s) are pinned to one access point and cannot roam: %s",
            &[&pinned.len(), &joined],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor drops the pin so the network roams again",
        ));
    }
    let mut failed: Vec<String> = Vec::new();
    for profile in pinned {
        if unpin(&profile.name).is_err() {
            failed.push(profile.name.clone());
        }
    }
    if !failed.is_empty() {
        return super::fail_res(redku_i18n::tf(
            "could not unpin %d access-point-pinned profile(s): %s",
            &[&failed.len(), &failed.join(", ")],
        ))
        .with_fix("redku doctor");
    }
    super::fixed_res(redku_i18n::tf(
        "dropped the access-point pin from %d Wi-Fi profile(s): %s; they roam again",
        &[&pinned.len(), &joined],
    ))
}

pub(crate) fn reconcile_wifi_bssid_pin(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (pinned, err) = match (hooks.list_pinned_bssid_profiles)() {
        Ok(pinned) => (pinned, None),
        Err(err) => (Vec::new(), Some(err)),
    };
    plan_wifi_bssid_pins(&pinned, err.as_deref(), check_only, &|name| {
        (hooks.unpin_bssid_profile)(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn terse_fields_cases() {
        assert_eq!(
            terse_fields("Home WiFi:802-11-wireless"),
            ["Home WiFi", "802-11-wireless"]
        );
        assert_eq!(
            terse_fields(r#"My\:Network:802-11-wireless"#),
            ["My:Network", "802-11-wireless"]
        );
        assert_eq!(
            terse_fields(r#"back\\slash:802-11-wireless"#),
            [r"back\slash", "802-11-wireless"]
        );
        assert_eq!(terse_fields("onlyone"), ["onlyone"]);
    }

    fn pinned(name: &str) -> PinnedBssidProfile {
        PinnedBssidProfile {
            name: name.to_string(),
            bssid: "AA:BB:CC:DD:EE:FF".to_string(),
        }
    }

    #[test]
    fn plan_wifi_bssid_pins_cases() {
        let ok_unpin = |_name: &str| Ok(());
        // Read error: warn, touch nothing.
        let result = plan_wifi_bssid_pins(&[], Some("boom"), false, &ok_unpin);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        // No pins: ok.
        let result = plan_wifi_bssid_pins(&[], None, false, &ok_unpin);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        // Check-only: would-fix naming the profile.
        let result = plan_wifi_bssid_pins(&[pinned("Home")], None, true, &|_| {
            panic!("check-only unpinned")
        });
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(result.detail.contains("Home"), "{result:?}");
        // Apply unpins.
        let unpinned = Rc::new(RefCell::new(Vec::<String>::new()));
        let recorded = unpinned.clone();
        let result = plan_wifi_bssid_pins(&[pinned("Home")], None, false, &move |name: &str| {
            recorded.borrow_mut().push(name.to_string());
            Ok(())
        });
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(unpinned.borrow().clone(), ["Home"]);
        // Failure surfaces.
        let result = plan_wifi_bssid_pins(&[pinned("Home")], None, false, &|_name| {
            Err("boom".to_string())
        });
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
    }
}
