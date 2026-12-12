//! The redku package channel, mirroring `reconcileRyokuChannel` in
//! `doctor/doctor.go`. Redku is a local package built from its
//! checkout: there is no repository, no keyring and no channel to
//! converge. Never write a stanza here. The only thing worth
//! reporting is one carried over from a pre-fork install, because it
//! points pacman at a server this fork does not publish and a
//! `pacman -Sy` then fails on it. Name it and leave the file to its
//! owner.

/// A [redku] section header on its own line.
fn has_repo_stanza(conf: &str) -> bool {
    conf.lines()
        .any(|line| line.starts_with("[redku]") && line["[redku]".len()..].trim().is_empty())
}

pub(crate) fn reconcile_ryoku_channel(_check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (note, applicable) = super::pacman_host("the Redku pacman channel check", hooks);
    if !applicable {
        return note.expect("pacmanHost returns a note when not applicable");
    }
    if !(hooks.package_installed)("redku-desktop") {
        return super::ok_res(redku_i18n::t(
            "not a packaged install (desktop runs from a checkout)",
        ));
    }
    let conf_path = (hooks.pacman_conf)();
    if let Ok(conf) = std::fs::read_to_string(&conf_path) {
        if has_repo_stanza(&conf) {
            return super::warn_res(redku_i18n::t("pacman.conf carries a [redku] repo that Redku does not publish; package syncs fail while it is there"))
                .with_fix(redku_i18n::tf("remove the [redku] stanza from %s", &[&conf_path]));
        }
    }
    super::note_res(redku_i18n::t(
        "redku-desktop is a local build; Redku publishes no package channel",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn repo_stanza_detection() {
        assert!(has_repo_stanza("[options]\n\n[redku]\nServer = x\n"));
        assert!(has_repo_stanza("[redku]  \n"));
        assert!(!has_repo_stanza("[redku-testing]\n"));
        assert!(!has_repo_stanza("#[redku]\n"));
        assert!(!has_repo_stanza("[options]\n"));
    }

    #[test]
    fn channel_warns_on_stale_stanza() {
        let dir = crate::sys::testenv::temp_dir("channel");
        let conf = dir.join("pacman.conf");
        std::fs::write(&conf, "[options]\n\n[redku]\nServer = x\n").unwrap();
        let hooks = super::super::Hooks {
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            package_installed: Rc::new(|name| name == "redku-desktop"),
            pacman_conf: Rc::new({
                let conf = conf.to_string_lossy().into_owned();
                move || conf.clone()
            }),
            ..super::super::Hooks::default()
        };
        let result = reconcile_ryoku_channel(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        let conf_text = conf.to_string_lossy().into_owned();
        assert!(result.remedy.contains(conf_text.as_str()), "{result:?}");
    }
}
