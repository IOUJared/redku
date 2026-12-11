//! The `capabilities` verb, mirroring `ryoku/cli/internal/host/capabilities.go`
//! (`Capabilities`) and the `fedoraTablePath` helper from
//! `ryoku/cli/internal/host/dnf.go`: one JSON object describing the host's
//! package manager, init, snapshots, AUR, and account management.

use serde::Serialize;

use crate::app::App;
use crate::detect::{detect_init, detect_package_manager, InitSystem, PackageManager};
use crate::exit::{EXIT_OK, EXIT_USAGE};
use crate::snapshots::snapshots;
use crate::users::{users_capability, UsersCapability};

/// The package table a Fedora (dnf) host reports when none is overridden.
const FEDORA_PACKAGE_TABLE: &str = "/usr/share/redku/packages/fedora.tsv";

/// The default (void) package table; a dnf host swaps this for the fedora one.
const VOID_PACKAGE_TABLE: &str = "/usr/share/redku/packages/void.tsv";

/// A boolean capability with the reason it is unavailable ("" when supported).
#[derive(Serialize)]
struct Capability {
    supported: bool,
    reason: String,
}

/// The host capabilities object, in the exact key order Go's `encoding/json`
/// emits.
#[derive(Serialize)]
struct HostCapabilities {
    #[serde(rename = "packageManager")]
    package_manager: PackageManager,
    init: InitSystem,
    #[serde(rename = "packageTable", skip_serializing_if = "String::is_empty")]
    package_table: String,
    snapshots: Capability,
    aur: Capability,
    users: UsersCapability,
}

/// Which package table `capabilities` reports: `REDKU_HOST_PKG_TABLE` wins;
/// else the configured table unless it is the void default; else the fedora
/// table. Mirrors Go's `fedoraTablePath`.
fn fedora_table_path(app: &App) -> String {
    let override_path = app.getenv("REDKU_HOST_PKG_TABLE");
    if !override_path.is_empty() {
        return override_path;
    }
    let configured = app.package_table();
    if !configured.is_empty() && configured != VOID_PACKAGE_TABLE {
        return configured.to_string();
    }
    FEDORA_PACKAGE_TABLE.to_string()
}

/// The `capabilities` verb: print the host's capabilities as one JSON object.
/// `args[0]` is the verb, exactly as Go's `Execute` dispatch passes it.
pub fn capabilities_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 1 {
        return EXIT_USAGE;
    }
    let manager = match detect_package_manager(app) {
        Ok(manager) => manager,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let init = match detect_init(app) {
        Ok(init) => init,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let (snapshots_supported, snapshots_reason) = snapshots(app);
    let aur = manager == PackageManager::Pacman;
    let aur_reason = if aur {
        String::new()
    } else {
        match manager {
            PackageManager::XBPS => {
                redku_i18n::t("The AUR is an Arch Linux service; Void installs come from XBPS.")
                    .to_string()
            }
            PackageManager::DNF => {
                redku_i18n::t("The AUR is an Arch Linux service; Fedora installs come from DNF.")
                    .to_string()
            }
            PackageManager::Pacman => String::new(),
        }
    };
    let package_table = if manager == PackageManager::DNF {
        fedora_table_path(app)
    } else {
        String::new()
    };
    let value = HostCapabilities {
        package_manager: manager,
        init,
        package_table,
        snapshots: Capability {
            supported: snapshots_supported,
            reason: snapshots_reason,
        },
        aur: Capability {
            supported: aur,
            reason: aur_reason,
        },
        users: users_capability(app),
    };
    match serde_json::to_string(&value) {
        Ok(json) => {
            app.write_stdout_line(&json);
            EXIT_OK
        }
        Err(err) => app.failf(
            redku_i18n::t("encode capabilities: %v"),
            &[&err.to_string()],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{test_app, FakeRunner};

    /// The `/etc/passwd` fixture, mirroring Go's `usersPasswdFixture`. The
    /// `wheel` members and the human accounts keep the account database valid;
    /// the capability path reads only the group map.
    const PASSWD_FIXTURE: &str = "root:x:0:0:root:/root:/bin/bash
daemon:x:2:2:daemon:/sbin:/usr/bin/nologin
alice:x:1000:1000:Alice Example,,,:/home/alice:/bin/bash
bob:x:1001:1001:Bob Example:/home/bob:/bin/zsh
nobody:x:65534:65534:Nobody:/:/usr/bin/nologin
";

    /// The `/etc/group` fixture, mirroring Go's `usersGroupFixture`. `video`,
    /// `libvirt` and `audio` are deliberately absent, so the `devices`,
    /// `virtualization` and `audio` permissions collapse to what remains (and
    /// `audio` drops out entirely).
    const GROUP_FIXTURE: &str = "root:x:0:
wheel:x:10:alice
alice:x:1000:
bob:x:1001:
input:x:97:alice,bob
kvm:x:992:bob
docker:x:991:
";

    /// The `users` fragment every golden case shares.
    const USERS: &str = r#""users":{"supported":true,"reason":"","permissions":[{"id":"admin","label":"Administrator","groups":["wheel"]},{"id":"devices","label":"Devices","groups":["input"]},{"id":"virtualization","label":"Virtualization","groups":["kvm"]},{"id":"containers","label":"Containers","groups":["docker"]}],"storage":{"subvolumes":false,"quota":false,"reason":"Btrfs tools are not installed."}}"#;

    /// Writes the passwd and group fixtures to a fresh temp dir, mirroring
    /// Go's `writeUsersFixtures`, and returns their paths.
    fn write_users_fixtures() -> (String, String) {
        let dir = crate::testutil::temp_dir("users-fixtures");
        let passwd = dir.join("passwd");
        let group = dir.join("group");
        std::fs::write(&passwd, PASSWD_FIXTURE).unwrap();
        std::fs::write(&group, GROUP_FIXTURE).unwrap();
        (
            passwd.to_string_lossy().into_owned(),
            group.to_string_lossy().into_owned(),
        )
    }

    #[test]
    fn capabilities_json_for_supported_hosts() {
        let cases: [(&str, &str, &str); 3] = [
            (
                "pacman",
                "systemd",
                r#"{"packageManager":"pacman","init":"systemd","snapshots":{"supported":true,"reason":""},"aur":{"supported":true,"reason":""},"#,
            ),
            (
                "xbps",
                "runit",
                r#"{"packageManager":"xbps","init":"runit","snapshots":{"supported":true,"reason":""},"aur":{"supported":false,"reason":"The AUR is an Arch Linux service; Void installs come from XBPS."},"#,
            ),
            (
                "dnf",
                "systemd",
                r#"{"packageManager":"dnf","init":"systemd","packageTable":"/usr/share/redku/packages/fedora.tsv","snapshots":{"supported":true,"reason":""},"aur":{"supported":false,"reason":"The AUR is an Arch Linux service; Fedora installs come from DNF."},"#,
            ),
        ];
        for (pkgmgr, init, prefix) in cases {
            let runner = FakeRunner::new();
            for name in ["chpasswd", "gpasswd", "useradd", "userdel", "usermod"] {
                runner.path(name, true);
            }
            let (mut app, stdout, stderr) = test_app(
                runner,
                &[("REDKU_HOST_PKGMGR", pkgmgr), ("REDKU_HOST_INIT", init)],
            );
            let (passwd_path, group_path) = write_users_fixtures();
            app.set_passwd_path(passwd_path);
            app.set_group_path(group_path);
            assert_eq!(
                capabilities_verb(&mut app, &["capabilities".to_string()]),
                EXIT_OK,
                "{pkgmgr}/{init}"
            );
            let mut want = String::from(prefix);
            want.push_str(USERS);
            want.push_str("}\n");
            assert_eq!(stdout.text(), want, "{pkgmgr}/{init}");
            assert_eq!(stderr.text(), "", "{pkgmgr}/{init}");
        }
    }

    #[test]
    fn capabilities_rejects_arguments() {
        let (mut app, _, _) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "pacman"),
                ("REDKU_HOST_INIT", "systemd"),
            ],
        );
        assert_eq!(
            capabilities_verb(&mut app, &["capabilities".to_string(), "extra".to_string()]),
            EXIT_USAGE
        );
    }
}
