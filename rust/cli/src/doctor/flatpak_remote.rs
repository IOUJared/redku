//! The flatpak app channel, mirroring
//! `doctor/reconcile_flatpak.go`: Redku ships the flatpak client in
//! the offline closure but no configured remote. This is
//! deliberately a no-op when flatpak is absent or the machine
//! cannot reach flathub — the remote then appears on the first
//! online `redku update`.

const FLATHUB_REPO: &str = "https://flathub.org/repo/flathub.flatpakrepo";

pub(crate) fn reconcile_flatpak_remote(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !(hooks.flatpak_present)() {
        return super::ok_res(redku_i18n::t(
            "no flatpak installed; the app channel is not needed",
        ));
    }
    if (hooks.flathub_configured)() {
        return super::ok_res(redku_i18n::t("the flathub remote is configured"));
    }
    // Offline is the expected state of a fresh offline install, so
    // it is a note rather than a warning.
    if !(hooks.flathub_reachable)() {
        return super::note_res(redku_i18n::t(
            "no flathub remote yet, and flathub is not reachable to add one",
        ))
        .with_fix(redku_i18n::t(
            "connect to a network and run `redku update`; it adds the remote",
        ));
    }
    if check_only {
        return super::note_res(redku_i18n::t("the flathub remote is missing"))
            .with_fix(redku_i18n::t("redku doctor (adds the flathub remote)"));
    }
    if let Err(err) = (hooks.add_flathub)() {
        return super::warn_res(redku_i18n::tf(
            "could not add the flathub remote: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::tf(
            "add it by hand: sudo flatpak remote-add --if-not-exists flathub %s",
            &[&FLATHUB_REPO],
        ));
    }
    super::fixed_res(redku_i18n::t(
        "added the flathub remote, so flatpak apps can be installed and updated",
    ))
}

/// Whether any flathub remote is already known, in either scope.
pub(crate) fn flathub_configured() -> bool {
    let (out, _code, err) =
        crate::sys::run_out_timeout("flatpak", &["remotes", "--columns=name"], 10);
    if err.is_some() && out.trim().is_empty() {
        return false;
    }
    out.lines()
        .any(|line| line.trim().eq_ignore_ascii_case("flathub"))
}

/// A cheap liveness probe, not a download: flatpak reads the repo
/// description itself, with curl as the fallback. Bounded, because
/// a captive portal will accept the connection and never answer.
pub(crate) fn flathub_reachable() -> bool {
    let (_out, code, err) = crate::sys::run_out_timeout(
        "flatpak",
        &[
            "remote-info",
            "--log",
            "flathub",
            "org.freedesktop.Platform",
        ],
        8,
    );
    if err.is_none() && code == 0 {
        return true;
    }
    let (_out, code, err) = crate::sys::run_out_timeout(
        "curl",
        &["-fsS", "--max-time", "6", "-o", "/dev/null", FLATHUB_REPO],
        8,
    );
    err.is_none() && code == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn flatpak_hooks(
        configured: bool,
        reachable: bool,
        add_err: Option<String>,
        adds: Rc<Cell<i32>>,
    ) -> super::super::Hooks {
        super::super::Hooks {
            flatpak_present: Rc::new(|| true),
            flathub_configured: Rc::new(move || configured),
            flathub_reachable: Rc::new(move || reachable),
            add_flathub: Rc::new(move || {
                adds.set(adds.get() + 1);
                match &add_err {
                    Some(err) => Err(err.clone()),
                    None => Ok(()),
                }
            }),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn flatpak_remote_reconcile_cases() {
        for (
            name,
            configured,
            reachable,
            add_err,
            check_only,
            want_status,
            want_adds,
            detail_has,
        ) in [
            (
                "already configured is a no-op",
                true,
                true,
                None,
                false,
                super::super::RecStatus::Ok,
                0,
                "configured",
            ),
            (
                "offline install stays quiet and adds nothing",
                false,
                false,
                None,
                false,
                super::super::RecStatus::Note,
                0,
                "not reachable",
            ),
            (
                "online and missing gets added",
                false,
                true,
                None,
                false,
                super::super::RecStatus::Fixed,
                1,
                "added the flathub remote",
            ),
            (
                "check-only reports without writing",
                false,
                true,
                None,
                true,
                super::super::RecStatus::Note,
                0,
                "missing",
            ),
            (
                "a failed add warns with a hand fix",
                false,
                true,
                Some("boom".to_string()),
                false,
                super::super::RecStatus::Warn,
                1,
                "could not add",
            ),
        ] {
            let adds = Rc::new(Cell::new(0));
            let hooks = flatpak_hooks(configured, reachable, add_err, adds.clone());
            let got = reconcile_flatpak_remote(check_only, &hooks);
            assert_eq!(got.status, want_status, "{name}: {got:?}");
            assert_eq!(adds.get(), want_adds, "{name}");
            assert!(
                got.detail.contains(detail_has),
                "{name}: detail {:?} lacks {detail_has:?}",
                got.detail
            );
        }
    }

    #[test]
    fn flatpak_offline_remedy_names_the_network() {
        let adds = Rc::new(Cell::new(0));
        let hooks = flatpak_hooks(false, false, None, adds);
        let got = reconcile_flatpak_remote(false, &hooks);
        assert!(
            got.remedy.contains("network"),
            "remedy {:?} should name the network as the prerequisite",
            got.remedy
        );
    }
}
