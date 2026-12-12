//! Snapshot read access, mirroring `reconcileSnapperAccess` in
//! `doctor/doctor.go`: grant the primary user read access to the root
//! snapshots so `redku status` (and the Hub panel, the update island)
//! can count them without sudo — snapper's own ALLOW_USERS + SYNC_ACL
//! mechanism. Idempotent and gated on whether an unprivileged read
//! already works, so it never has to read the 0640 config to know.

/// Grants the desktop user snapshot read access. A stale ALLOW_USERS
/// entry naming a renamed-away account makes snapper refuse every
/// command, set-config included, so those are dropped from the config
/// text first.
pub(crate) fn reconcile_snapper_access(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (supported, reason) = (hooks.snapshots)();
    if !supported {
        return super::note_res(reason);
    }
    if !crate::sys::has("snapper") || !crate::sys::exists("/etc/snapper/configs/root") {
        return super::ok_res(redku_i18n::t(
            "root snapshots not configured, no access to grant",
        ));
    }
    let user = super::doctor_user();
    if user.is_empty() || user == "root" {
        return super::ok_res(redku_i18n::t("no primary user to grant snapshot access to"));
    }
    if snapper_readable_unprivileged() {
        return super::ok_res(redku_i18n::t("snapshots are readable without sudo"));
    }
    let contents = super::snapper::snapper_root_config_contents();
    if check_only {
        let (_, stale) = live_snapshot_readers(
            hooks,
            &super::snapper::config_value(&contents, "ALLOW_USERS"),
        );
        if !stale.is_empty() {
            return super::would_res(redku_i18n::tf(
                "the snapshot config still allows %s, no longer an account on this system, so snapper refuses every command including cleanup",
                &[&stale.join(" ")],
            ))
            .with_fix(redku_i18n::tf(
                "drop the missing accounts from ALLOW_USERS and grant %s read access",
                &[&user],
            ));
        }
        return super::would_res(redku_i18n::t(
            "`redku status` cannot count snapshots without a cached sudo credential, so it can read as \"0\" on a machine that has them",
        ))
        .with_fix(redku_i18n::tf(
            "grant %s read access (snapper ALLOW_USERS + SYNC_ACL)",
            &[&user],
        ));
    }
    // ALLOW_USERS is a list; writing only this user locks every other
    // account out.
    let mut contents = contents;
    if contents.is_empty() && crate::sys::run("sudo", &["-v"]).is_ok() {
        contents = super::snapper::snapper_root_config_contents();
    }
    if contents.is_empty() {
        return super::fail_res(redku_i18n::tf(
            "could not read the snapper root config, so %s was not added beside the accounts it already allows",
            &[&user],
        ))
        .with_fix(redku_i18n::tf(
            "sudo snapper -c root set-config ALLOW_USERS=\"<accounts already listed> %s\" SYNC_ACL=yes",
            &[&user],
        ));
    }
    let (live, stale) = live_snapshot_readers(
        hooks,
        &super::snapper::config_value(&contents, "ALLOW_USERS"),
    );
    if !stale.is_empty() {
        // snapper cannot load a config naming a missing account,
        // set-config included.
        let rewritten = super::snapper::with_config_value(&contents, "ALLOW_USERS", &live);
        if let Err(err) =
            super::snapper::write_root_file("/etc/snapper/configs/root", &rewritten, "0640")
        {
            return super::fail_res(redku_i18n::tf(
                "dropping %s from the snapshot readers: %v",
                &[&stale.join(" "), &err],
            ))
            .with_fix(redku_i18n::t(
                "edit ALLOW_USERS in /etc/snapper/configs/root to list only existing accounts",
            ));
        }
    }
    let allow = allow_users_with(&live, &user);
    if let Err(err) = crate::sys::run(
        "sudo",
        &[
            "snapper",
            "-c",
            "root",
            "set-config",
            &format!("ALLOW_USERS={allow}"),
            "SYNC_ACL=yes",
        ],
    ) {
        return super::fail_res(redku_i18n::tf(
            "granting %s snapshot read access: %v",
            &[&user, &err],
        ))
        .with_fix(redku_i18n::tf(
            "sudo snapper -c root set-config ALLOW_USERS=\"%s\" SYNC_ACL=yes",
            &[&allow],
        ));
    }
    if !snapper_readable_unprivileged() {
        return super::warn_res(redku_i18n::tf(
            "granted %s snapshot access, but an unprivileged read still fails; the ACL sync may land on the next snapshot",
            &[&user],
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "granted %s read access to snapshots (ALLOW_USERS, SYNC_ACL); `redku status` counts them without sudo now",
        &[&user],
    ))
}

/// The ALLOW_USERS list with `user` added when not already there.
pub(crate) fn allow_users_with(current: &str, user: &str) -> String {
    let mut users: Vec<&str> = current.split_whitespace().collect();
    if !users.contains(&user) {
        users.push(user);
    }
    users.join(" ")
}

/// Splits the current ALLOW_USERS into accounts that still exist and
/// stale ones (renamed away, deleted). Mirrors `liveSnapshotReaders`.
pub(crate) fn live_snapshot_readers(hooks: &super::Hooks, current: &str) -> (String, Vec<String>) {
    let mut live: Vec<&str> = Vec::new();
    let mut stale: Vec<String> = Vec::new();
    for name in current.split_whitespace() {
        if (hooks.account_exists)(name) {
            live.push(name);
        } else {
            stale.push(name.to_string());
        }
    }
    (live.join(" "), stale)
}

/// Whether the current user can list the root snapshots without
/// escalating — i.e. the ALLOW_USERS + SYNC_ACL grant is in effect. It
/// runs snapper directly (no sudo), so it never prompts. A denied read
/// prints "No permissions." to stderr but still exits 0, so success is
/// judged by a real CSV listing on stdout (its header), not the exit
/// code.
fn snapper_readable_unprivileged() -> bool {
    let Ok(out) = crate::sys::run_out(
        "snapper",
        &["-c", "root", "--csvout", "list", "--columns", "number"],
    ) else {
        return false;
    };
    for line in out.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return trimmed.starts_with("number");
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn allow_users_with_cases() {
        for (current, user, want) in [
            ("", "nero", "nero"),
            ("nero", "alice", "nero alice"),
            ("nero  alice", "alice", "nero alice"),
        ] {
            assert_eq!(allow_users_with(current, user), want);
        }
    }

    #[test]
    fn snapshot_readers_drop_renamed_account() {
        let hooks = super::super::Hooks {
            account_exists: Rc::new(|name: &str| name == "rohn" || name == "alice"),
            ..super::super::Hooks::default()
        };
        let config = "SUBVOLUME=\"/\"\nALLOW_USERS=\"you alice\"\nSYNC_ACL=\"yes\"\n";
        let (live, stale) = live_snapshot_readers(
            &hooks,
            &super::super::snapper::config_value(config, "ALLOW_USERS"),
        );
        assert_eq!(live, "alice");
        assert_eq!(stale, ["you"]);
        assert_eq!(
            super::super::snapper::with_config_value(config, "ALLOW_USERS", &live),
            "SUBVOLUME=\"/\"\nALLOW_USERS=\"alice\"\nSYNC_ACL=\"yes\"\n"
        );
        assert_eq!(allow_users_with(&live, "rohn"), "alice rohn");
        assert_eq!(
            super::super::snapper::with_config_value("SUBVOLUME=\"/\"\n", "ALLOW_USERS", "rohn"),
            "SUBVOLUME=\"/\"\nALLOW_USERS=\"rohn\"\n"
        );
    }
}
