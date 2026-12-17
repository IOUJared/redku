//! A portal frontend left over from a previous session, mirroring
//! `doctor/reconcile_portal_session.go`: xdg-desktop-portal is only
//! PartOf=graphical-session.target and nothing ever stops that
//! target, so logging out and back in leaves the old session's
//! frontend running. A ScreenCast request then times out inside it
//! instead of reaching the compositor's portal backend. A frontend
//! older than the session it serves cannot belong to this session,
//! and restarting it is enough; the backend re-registers on demand.

use std::time::Duration;

/// The contract every app that asks "which screen should I share?"
/// depends on. Published by the portal frontend only when one of the
/// configured backends actually implements it.
const PORTAL_SCREEN_CAST_INTERFACE: &str = "org.freedesktop.portal.ScreenCast";

/// Field 22 of /proc/<pid>/stat, in clock ticks since boot. The comm
/// field may itself hold spaces and parentheses, so the count starts
/// at the LAST ')' instead of splitting the whole line.
pub(crate) fn parse_start_ticks(stat: &str) -> Option<u64> {
    let paren = stat.rfind(')')?;
    // state (field 3) is the first field after comm, so starttime
    // (22) is the 20th of what remains.
    let fields: Vec<&str> = stat[paren + 1..].split_whitespace().collect();
    if fields.len() < 20 {
        return None;
    }
    fields[19].parse::<u64>().ok()
}

pub(crate) fn proc_start_ticks(pid: i32) -> Option<u64> {
    let body = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_start_ticks(&body)
}

/// When this login session began, read from its leader process so
/// the check stays compositor-neutral: a portal frontend left from a
/// previous login predates this leader whatever window manager runs.
pub(crate) fn session_start_ticks() -> Option<u64> {
    let sid = std::env::var("XDG_SESSION_ID").unwrap_or_default();
    if sid.trim().is_empty() {
        return None;
    }
    let out = crate::sys::run_out(
        "loginctl",
        &["show-session", sid.trim(), "-p", "Leader", "--value"],
    )
    .ok()?;
    let pid: i32 = out.trim().parse().ok()?;
    if pid <= 0 {
        return None;
    }
    proc_start_ticks(pid)
}

/// The MainPID of a systemd user unit. Runit does not expose this
/// metadata; its session roster starts a fresh portal through D-Bus.
pub(crate) fn user_unit_main_pid(hooks: &super::Hooks, unit: &str) -> i32 {
    (hooks.portal_main_pid)(unit)
}

/// Which portal interfaces the running frontend publishes, and whether
/// the ScreenCast source mask reads empty. The probeable half is false
/// when the bus cannot be reached at all (no session, or no busctl),
/// which is not a finding.
pub(crate) fn portal_interface_exposed(hooks: &super::Hooks, iface: &str) -> (bool, bool, bool) {
    (hooks.portal_interface_exposed)(iface)
}

/// Names the ScreenCast interface and its empty source mask out of a
/// `busctl introspect` listing. A backend crash can leave ScreenCast
/// published with a stale, empty mask: the interface is there, but it
/// offers no sources. The mask only counts inside the ScreenCast
/// interface block, mirroring Go's parse.
pub(crate) fn parse_screencast_probe(out: &str, iface: &str) -> (bool, bool) {
    let (mut exposed, mut empty) = (false, false);
    for line in out.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 2 && fields[1] == "interface" {
            if exposed {
                break;
            }
            exposed = fields[0] == iface;
        } else if exposed && fields.len() >= 4 && fields[0] == ".AvailableSourceTypes" {
            empty = fields[3] == "0";
        }
    }
    (exposed, empty)
}

fn portal_backend_fault(hooks: &super::Hooks) -> super::RecResult {
    let backend = (hooks.portal_caps)()
        .map(|(_name, backend)| backend)
        .unwrap_or_default();
    let pkgs = super::report::portal_frontends(&backend);
    if pkgs.is_empty() {
        return super::warn_res(redku_i18n::t("screen share offers no source picker: this session's portal publishes no ScreenCast interface"))
            .with_fix(redku_i18n::t(
                "redku doctor --check, then reinstall the desktop portal backend",
            ));
    }
    let installed = pkgs.iter().any(|pkg| (hooks.package_installed)(pkg));
    if !installed {
        return super::warn_res(redku_i18n::t("screen share offers no source picker: the portal backend this desktop needs is not installed"))
            .with_fix((hooks.install_advice)(&pkgs));
    }
    if (hooks.init_system)()
        .map(|init| init == "runit")
        .unwrap_or(false)
    {
        return super::note_res(redku_i18n::t("screen share offers no source picker: the installed portal backend did not publish its D-Bus interface; log out and back in to restart it"));
    }
    super::warn_res(redku_i18n::t("screen share offers no source picker: the portal backend is installed but never published its interface"))
        .with_fix(format!(
            "redku-host svc --user restart xdg-desktop-portal-{backend}.service"
        ))
}

pub(crate) fn reconcile_portal_session(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let fe_pid = user_unit_main_pid(hooks, "xdg-desktop-portal.service");
    let (exposed, empty, probeable) = portal_interface_exposed(hooks, PORTAL_SCREEN_CAST_INTERFACE);
    if !probeable {
        // No bus to interrogate: fall back to the lifetime check,
        // which is the only signal available and still catches a
        // frontend from a dead login.
        return reconcile_portal_lifetime(check_only, hooks, fe_pid);
    }

    let stale = |hooks: &super::Hooks| -> bool {
        let Some(session_start) = (hooks.session_start_ticks)() else {
            return false;
        };
        if fe_pid == 0 {
            return false;
        }
        proc_start_ticks(fe_pid)
            .map(|fe_start| fe_start < session_start)
            .unwrap_or(false)
    };

    if exposed && !empty && !stale(hooks) {
        return super::ok_res(redku_i18n::t("screen share can offer a source picker"));
    }

    // Either the frontend is left over from a previous login (its
    // backends are bound to a dead Wayland session, so a ScreenCast
    // request times out inside it) or ScreenCast was never published
    // at all. Restarting is the one action that can fix the first
    // and is a cheap re-test for the second.
    if check_only {
        if empty {
            return super::would_res(redku_i18n::t(
                "the desktop portal has no screen sharing sources",
            ))
            .with_fix("redku doctor --only portal-session");
        }
        if exposed {
            return super::would_res(redku_i18n::t("the portal frontend predates this login session; screen share can silently share nothing"))
                .with_fix(redku_i18n::t("redku doctor restarts xdg-desktop-portal"));
        }
        return portal_backend_fault(hooks);
    }

    if fe_pid != 0 {
        let code = (hooks.service)(&["--user", "restart", "xdg-desktop-portal.service"]);
        if code != super::EXIT_OK {
            return super::fail_res(redku_i18n::tf(
                "could not restart the portal frontend (service exit %d)",
                &[&code],
            ))
            .with_fix("redku-host svc --user restart xdg-desktop-portal.service");
        }
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(500));
            let (exposed, empty, _) = portal_interface_exposed(hooks, PORTAL_SCREEN_CAST_INTERFACE);
            if exposed && !empty {
                return super::fixed_res(redku_i18n::t(
                    "restarted the portal frontend; screen share picks a source again",
                ));
            }
        }
    }
    portal_backend_fault(hooks)
}

/// The pre-probe check: a frontend older than the login session it
/// serves cannot belong to it. Kept for shells where the bus cannot
/// be interrogated.
fn reconcile_portal_lifetime(
    check_only: bool,
    hooks: &super::Hooks,
    fe_pid: i32,
) -> super::RecResult {
    let Some(session_start) = (hooks.session_start_ticks)() else {
        return super::ok_res(redku_i18n::t("no running session to compare against"));
    };
    if fe_pid == 0 {
        return super::ok_res(redku_i18n::t(
            "portal frontend not running; it activates fresh on first use",
        ));
    }
    let Some(fe_start) = proc_start_ticks(fe_pid) else {
        return super::ok_res(redku_i18n::t(
            "could not read the portal frontend's start time",
        ));
    };
    if fe_start >= session_start {
        return super::ok_res(redku_i18n::t("portal frontend belongs to this session"));
    }
    if check_only {
        return super::would_res(redku_i18n::t("the portal frontend predates this login session; screen share opens no source picker and silently shares nothing"))
            .with_fix(redku_i18n::t("redku doctor restarts xdg-desktop-portal"));
    }
    let code = (hooks.service)(&["--user", "restart", "xdg-desktop-portal.service"]);
    if code != super::EXIT_OK {
        return super::fail_res(redku_i18n::tf(
            "could not restart the portal frontend (service exit %d)",
            &[&code],
        ))
        .with_fix("redku-host svc --user restart xdg-desktop-portal.service");
    }
    super::fixed_res(redku_i18n::t(
        "restarted the portal frontend against this session; screen share picks a source again",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn parse_start_ticks_reads_field_twenty_two() {
        // Fields after comm run from field 3 (state) upward; the
        // 20th of them is starttime (field 22).
        let rest: Vec<String> = (3..=22).map(|n| n.to_string()).collect();
        let stat = format!("999 (xdg-desktop-portal) {}", rest.join(" "));
        assert_eq!(parse_start_ticks(&stat), Some(22));
    }

    #[test]
    fn parse_start_ticks_survives_comm_with_spaces_and_parens() {
        let rest: Vec<String> = (3..=22).map(|n| n.to_string()).collect();
        let stat = format!("42 (weird (comm) with parens) {}", rest.join(" "));
        assert_eq!(parse_start_ticks(&stat), Some(22));
    }

    #[test]
    fn parse_start_ticks_rejects_unusable_lines() {
        assert_eq!(parse_start_ticks("no parens here"), None);
        assert_eq!(parse_start_ticks("1 (x) S short"), None);
        let rest: Vec<String> = (3..=21).map(|n| n.to_string()).collect();
        let stat = format!("1 (x) {}", rest.join(" "));
        assert_eq!(
            parse_start_ticks(&stat),
            None,
            "19 fields after comm is one short"
        );
        let mut rest: Vec<String> = (3..=22).map(|n| n.to_string()).collect();
        rest[19] = "notanumber".to_string();
        let stat = format!("1 (x) {}", rest.join(" "));
        assert_eq!(parse_start_ticks(&stat), None);
    }

    #[test]
    fn parse_start_ticks_matches_real_proc_self() {
        let body = std::fs::read_to_string("/proc/self/stat").unwrap();
        let ticks = parse_start_ticks(&body).expect("self stat parses");
        assert!(ticks > 0);
    }

    fn portal_hooks() -> super::super::Hooks {
        super::super::Hooks {
            portal_caps: Rc::new(|| Some(("hyprland".to_string(), "hyprland".to_string()))),
            init_system: Rc::new(|| Ok("systemd".to_string())),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn portal_session_passes_only_when_screencast_published() {
        let mut hooks = portal_hooks();
        hooks.portal_interface_exposed = Rc::new(|_| (true, false, true));
        hooks.session_start_ticks = Rc::new(|| None);
        hooks.portal_main_pid = Rc::new(|_| 0);
        let result = reconcile_portal_session(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn portal_session_names_missing_backend_package() {
        let mut hooks = portal_hooks();
        hooks.portal_interface_exposed = Rc::new(|_| (false, false, true));
        hooks.session_start_ticks = Rc::new(|| None);
        hooks.portal_main_pid = Rc::new(|_| 0);
        hooks.package_installed = Rc::new(|_| false);
        hooks.install_advice =
            Rc::new(|names: &[String]| format!("sudo install {}", names.join(" ")));
        let result = reconcile_portal_session(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("not installed"), "{result:?}");
        assert!(
            result.remedy.contains("xdg-desktop-portal-hyprland"),
            "{result:?}"
        );
    }

    #[test]
    fn portal_session_distinguishes_dead_backend_from_missing() {
        let mut hooks = portal_hooks();
        hooks.portal_interface_exposed = Rc::new(|_| (false, false, true));
        hooks.session_start_ticks = Rc::new(|| None);
        hooks.portal_main_pid = Rc::new(|_| 0);
        hooks.package_installed = Rc::new(|_| true);
        let result = reconcile_portal_session(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(
            result
                .remedy
                .contains("redku-host svc --user restart xdg-desktop-portal-hyprland.service"),
            "{result:?}"
        );
    }

    #[test]
    fn portal_session_stays_quiet_without_a_bus() {
        let mut hooks = portal_hooks();
        hooks.portal_interface_exposed = Rc::new(|_| (false, false, false));
        hooks.session_start_ticks = Rc::new(|| None);
        hooks.portal_main_pid = Rc::new(|_| 0);
        let result = reconcile_portal_session(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn parse_screencast_probe_reads_the_source_mask() {
        let out = "\
org.freedesktop.portal.ScreenCast          interface  -
.AvailableSourceTypes                     property  u      0
org.freedesktop.portal.Screenshot         interface  -
.AvailableSourceTypes                     property  u      7
";
        assert_eq!(
            parse_screencast_probe(out, PORTAL_SCREEN_CAST_INTERFACE),
            (true, true),
            "an empty mask inside ScreenCast is the broken picker"
        );
        let out = "\
org.freedesktop.portal.ScreenCast          interface  -
.AvailableSourceTypes                     property  u      7
";
        assert_eq!(
            parse_screencast_probe(out, PORTAL_SCREEN_CAST_INTERFACE),
            (true, false)
        );
        assert_eq!(
            parse_screencast_probe(
                "org.freedesktop.portal.Screenshot interface -",
                PORTAL_SCREEN_CAST_INTERFACE
            ),
            (false, false)
        );
        // A mask outside the ScreenCast block never counts.
        let out = "\
org.freedesktop.portal.Screenshot         interface  -
.AvailableSourceTypes                     property  u      0
";
        assert_eq!(
            parse_screencast_probe(out, PORTAL_SCREEN_CAST_INTERFACE),
            (false, false)
        );
    }

    #[test]
    fn portal_session_empty_mask_is_would_in_check_mode() {
        let mut hooks = portal_hooks();
        hooks.portal_interface_exposed = Rc::new(|_| (true, true, true));
        hooks.session_start_ticks = Rc::new(|| None);
        hooks.portal_main_pid = Rc::new(|_| 0);
        let result = reconcile_portal_session(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(
            result.detail.contains("no screen sharing sources"),
            "{result:?}"
        );
        assert!(
            result.remedy.contains("--only portal-session"),
            "{result:?}"
        );
    }

    #[test]
    fn portal_session_runit_uses_host_package_state() {
        let mut hooks = portal_hooks();
        hooks.init_system = Rc::new(|| Ok("runit".to_string()));
        hooks.portal_interface_exposed = Rc::new(|_| (false, false, true));
        hooks.session_start_ticks = Rc::new(|| None);
        hooks.portal_main_pid = Rc::new(|_| 0);
        hooks.package_installed = Rc::new(|_| true);
        let result = reconcile_portal_session(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.detail.contains("log out and back in"), "{result:?}");
    }
}
