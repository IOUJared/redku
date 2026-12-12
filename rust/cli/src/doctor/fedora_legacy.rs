//! Earlier Fedora boot-menu leftovers, mirroring
//! `doctor/reconcile_fedora_legacy_boot.go`: the console-plugin
//! BLS twins nobody maintains any more, and the
//! grub-boot-success.timer the old %post disabled for every user.

const LEGACY_CONSOLE_SUFFIX: &str = "~ryokuconsole";
const LEGACY_CONSOLE_PLUGIN: &str = "/usr/lib/kernel/install.d/95-redku-console.install";
const BOOT_SUCCESS_TIMER: &str = "grub-boot-success.timer";
const BOOT_SUCCESS_UNIT: &str = "/usr/lib/systemd/user/grub-boot-success.timer";
const BOOT_SUCCESS_MARKER: &str = "/var/lib/redku/migrations/grub-boot-success-timer";
const CONSOLE_TWINS_MARKER: &str = "/var/lib/redku/migrations/redku-console-entries";
const LEGACY_BLS_DIR: &str = "/boot/loader/entries";

/// What the reconciler looks at, lifted to a value so the plan is
/// testable without a real /boot or systemd.
#[derive(Debug, Clone, Default)]
struct LegacyBootState {
    plugin_present: bool,
    twins_checked: bool,
    entries_read: bool,
    entries: Vec<String>,
    timer_shipped: bool,
    timer_enabled: bool,
    timer_migrated: bool,
}

#[derive(Debug, Default)]
struct LegacyBootPlan {
    read_twins: bool,
    remove_twins: Vec<String>,
    mark_twins: bool,
    enable_timer: bool,
    mark_timer: bool,
}

impl LegacyBootPlan {
    fn empty(&self) -> bool {
        !self.read_twins
            && self.remove_twins.is_empty()
            && !self.mark_twins
            && !self.enable_timer
            && !self.mark_timer
    }
}

impl LegacyBootState {
    fn twins_pending(&self) -> bool {
        !self.plugin_present && !self.twins_checked
    }
}

/// Picks what to undo. Twins are left alone while the old plugin
/// is still installed, since it would only write them again.
fn plan_legacy_boot(s: &LegacyBootState) -> LegacyBootPlan {
    let mut p = LegacyBootPlan::default();
    if s.twins_pending() {
        p.read_twins = !s.entries_read;
        p.mark_twins = s.entries_read;
        for entry in &s.entries {
            let base = entry.rsplit('/').next().unwrap_or(entry);
            if base.ends_with(&format!("{LEGACY_CONSOLE_SUFFIX}.conf")) {
                p.remove_twins.push(entry.clone());
            }
        }
    }
    if s.timer_shipped && !s.timer_migrated {
        p.enable_timer = !s.timer_enabled;
        p.mark_timer = true;
    }
    p
}

/// Lists the BLS entries; `ask` lets sudo prompt, which a check
/// never does. (read, ok)
fn legacy_bls_entries(ask: bool) -> (Vec<String>, bool) {
    let mut args: Vec<&str> = Vec::new();
    if !ask {
        args.push("-n");
    }
    args.extend(["find", LEGACY_BLS_DIR, "-maxdepth", "1", "-name", "*.conf"]);
    match crate::sys::run_out("sudo", &args) {
        Ok(out) => (out.split_whitespace().map(str::to_string).collect(), true),
        Err(_) => (Vec::new(), false),
    }
}

fn global_timer_enabled() -> bool {
    crate::sys::run_quiet(
        "systemctl",
        &["--global", "is-enabled", "--quiet", BOOT_SUCCESS_TIMER],
    )
    .is_ok()
}

fn gather_legacy_boot_state(check_only: bool) -> LegacyBootState {
    let mut s = LegacyBootState {
        plugin_present: crate::sys::exists(LEGACY_CONSOLE_PLUGIN),
        twins_checked: crate::sys::exists(CONSOLE_TWINS_MARKER),
        timer_shipped: crate::sys::exists(BOOT_SUCCESS_UNIT),
        timer_enabled: global_timer_enabled(),
        timer_migrated: crate::sys::exists(BOOT_SUCCESS_MARKER),
        entries_read: false,
        entries: Vec::new(),
    };
    if s.twins_pending() {
        let (entries, read) = legacy_bls_entries(!check_only);
        s.entries = entries;
        s.entries_read = read;
    }
    s
}

pub(crate) fn reconcile_fedora_legacy_boot(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let plan = plan_legacy_boot(&gather_legacy_boot_state(check_only));
    if plan.empty() {
        return super::ok_res(redku_i18n::t(
            "no boot-menu leftovers from earlier Fedora packages",
        ));
    }
    if check_only {
        let mut found: Vec<String> = Vec::new();
        if plan.read_twins {
            found.push(redku_i18n::t(
                "the boot entries were not yet checked for Redku console twins (that needs sudo)",
            ).to_string());
        }
        if !plan.remove_twins.is_empty() {
            found.push(
                redku_i18n::t("Redku console boot entries no package keeps up to date").to_string(),
            );
        }
        if plan.enable_timer {
            found.push(
                redku_i18n::t("Fedora's grub-boot-success.timer is off for every user").to_string(),
            );
        }
        if found.is_empty() {
            return super::ok_res(redku_i18n::t(
                "no boot-menu leftovers from earlier Fedora packages",
            ));
        }
        return super::would_res(found.join("; ")).with_fix(redku_i18n::t(
            "redku doctor (removes them and turns the timer back on)",
        ));
    }

    let mut done: Vec<String> = Vec::new();
    if !plan.remove_twins.is_empty() {
        let mut argv: Vec<&str> = vec!["rm", "-f", "--"];
        argv.extend(plan.remove_twins.iter().map(String::as_str));
        if let Err(err) = crate::sys::sudo(&argv) {
            return super::fail_res(redku_i18n::tf(
                "removing the Redku console boot entries: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::tf(
                "sudo rm -f %s/*%s.conf",
                &[&LEGACY_BLS_DIR, &LEGACY_CONSOLE_SUFFIX],
            ));
        }
        done.push(redku_i18n::t("removed the Redku console boot entries").to_string());
    }
    if plan.mark_twins {
        if let Err(err) = crate::sys::sudo(&[
            "install",
            "-D",
            "-m",
            "0644",
            "/dev/null",
            CONSOLE_TWINS_MARKER,
        ]) {
            return super::fail_res(redku_i18n::tf(
                "recording the Redku console boot entry cleanup: %v",
                &[&err],
            ));
        }
    }
    if plan.enable_timer {
        if let Err(err) = crate::sys::sudo(&["systemctl", "--global", "enable", BOOT_SUCCESS_TIMER])
        {
            return super::fail_res(redku_i18n::tf(
                "turning %s back on: %v",
                &[&BOOT_SUCCESS_TIMER, &err],
            ))
            .with_fix(redku_i18n::tf(
                "sudo systemctl --global enable %s",
                &[&BOOT_SUCCESS_TIMER],
            ));
        }
        done.push(redku_i18n::t("turned Fedora's grub-boot-success.timer back on").to_string());
    }
    if plan.mark_timer {
        if let Err(err) = crate::sys::sudo(&[
            "install",
            "-D",
            "-m",
            "0644",
            "/dev/null",
            BOOT_SUCCESS_MARKER,
        ]) {
            return super::fail_res(redku_i18n::tf(
                "recording the %s migration: %v",
                &[&BOOT_SUCCESS_TIMER, &err],
            ));
        }
    }
    if plan.read_twins {
        return super::warn_res(redku_i18n::tf(
            "could not read %s to look for Redku console boot entries",
            &[&LEGACY_BLS_DIR],
        ))
        .with_fix(redku_i18n::tf(
            "sudo rm -f %s/*%s.conf",
            &[&LEGACY_BLS_DIR, &LEGACY_CONSOLE_SUFFIX],
        ));
    }
    if done.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no boot-menu leftovers from earlier Fedora packages",
        ));
    }
    super::fixed_res(done.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> LegacyBootState {
        LegacyBootState {
            plugin_present: false,
            twins_checked: false,
            entries_read: true,
            entries: vec![
                "/boot/loader/entries/abc-6.1~ryokuconsole.conf".to_string(),
                "/boot/loader/entries/abc-6.1.conf".to_string(),
            ],
            timer_shipped: true,
            timer_enabled: false,
            timer_migrated: false,
        }
    }

    #[test]
    fn plan_collects_twins_and_timer() {
        let p = plan_legacy_boot(&state());
        assert_eq!(p.remove_twins.len(), 1);
        assert!(p.mark_twins && p.enable_timer && p.mark_timer);
        assert!(!p.empty());
    }

    #[test]
    fn plan_leaves_twins_while_plugin_installed() {
        let mut s = state();
        s.plugin_present = true;
        s.timer_enabled = true;
        s.timer_migrated = true;
        assert!(plan_legacy_boot(&s).empty());
    }

    #[test]
    fn plan_reads_twins_when_unread() {
        let mut s = state();
        s.entries_read = false;
        s.entries.clear();
        let p = plan_legacy_boot(&s);
        assert!(p.read_twins && !p.mark_twins && p.remove_twins.is_empty());
    }

    #[test]
    fn plan_skips_checked_twins() {
        let mut s = state();
        s.twins_checked = true;
        let p = plan_legacy_boot(&s);
        assert!(p.remove_twins.is_empty() && !p.mark_twins && !p.read_twins);
    }
}
