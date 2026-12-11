//! Local-account reading and the account-management capability helpers,
//! mirroring `ryoku/cli/internal/host/users.go` (`localUser`, `localGroup`,
//! `userPermissionSpec`, `loadAccountDB`, `existingPermissionGroups`,
//! `userStorageCapabilities`, and the `usersCapability` JSON types). The
//! `capabilities` verb reads these; the deferred `users` verb slice reuses the
//! account database and permission specs.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::app::App;

/// One account as `/etc/passwd` records it. The `capabilities` verb discards
/// the user list and reads only the group map; the deferred `users` verb reads
/// these fields, so they stay even though this slice never does.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUser {
    pub name: String,
    pub full_name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

/// One group as `/etc/group` records it. The `capabilities` verb reads only
/// the map's keys (group presence); the deferred `users` verb reads the
/// members.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalGroup {
    pub name: String,
    pub gid: u32,
    pub members: HashSet<String>,
}

/// A permission the installer can grant. `groups` names the system groups that
/// together grant it; a permission is offered only when at least one of those
/// groups exists on the host.
pub struct PermissionSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub groups: &'static [&'static str],
}

/// The five permission specs, in the order `capabilities`/`users` report them.
/// Mirrors Go's `userPermissionSpecs`.
pub const PERMISSION_SPECS: &[PermissionSpec] = &[
    PermissionSpec {
        id: "admin",
        label: "Administrator",
        groups: &["wheel"],
    },
    PermissionSpec {
        id: "devices",
        label: "Devices",
        groups: &["input", "video"],
    },
    PermissionSpec {
        id: "audio",
        label: "Audio",
        groups: &["audio"],
    },
    PermissionSpec {
        id: "virtualization",
        label: "Virtualization",
        groups: &["kvm", "libvirt"],
    },
    PermissionSpec {
        id: "containers",
        label: "Containers",
        groups: &["docker"],
    },
];

/// One `users` permission capability entry.
#[derive(Serialize)]
pub struct UsersPermissionCapability {
    pub id: String,
    pub label: String,
    pub groups: Vec<String>,
}

/// The account-storage capability: whether homes can be Btrfs subvolumes and
/// quota-limited, and why not when they cannot.
#[derive(Serialize, Default)]
pub struct UsersStorageCapability {
    pub subvolumes: bool,
    pub quota: bool,
    pub reason: String,
}

/// The account-management capability: whether accounts can be managed at all,
/// the permissions the host can grant, and the storage capability.
#[derive(Serialize)]
pub struct UsersCapability {
    pub supported: bool,
    pub reason: String,
    pub permissions: Vec<UsersPermissionCapability>,
    pub storage: UsersStorageCapability,
}

/// Reads `/etc/passwd` and `/etc/group` into a user list and a group map,
/// mirroring Go's `loadAccountDB`. Empty and `#`-prefixed lines are skipped;
/// a malformed record is an error carrying the same text Go reports.
pub fn load_account_db(
    passwd_path: &str,
    group_path: &str,
) -> Result<(Vec<LocalUser>, HashMap<String, LocalGroup>), String> {
    let mut users = Vec::new();
    let passwd = std::fs::read_to_string(passwd_path).map_err(|err| err.to_string())?;
    for line in passwd.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() != 7 {
            return Err("invalid passwd entry".to_string());
        }
        let uid = fields[2]
            .parse::<u32>()
            .map_err(|_| format!("invalid uid for {}", fields[0]))?;
        let gid = fields[3]
            .parse::<u32>()
            .map_err(|_| format!("invalid gid for {}", fields[0]))?;
        let full_name = fields[4].split(',').next().unwrap_or("").to_string();
        users.push(LocalUser {
            name: fields[0].to_string(),
            full_name,
            uid,
            gid,
            home: fields[5].to_string(),
            shell: fields[6].to_string(),
        });
    }

    let mut groups = HashMap::new();
    let group_text = std::fs::read_to_string(group_path).map_err(|err| err.to_string())?;
    for line in group_text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() != 4 {
            return Err("invalid group entry".to_string());
        }
        let gid = fields[2]
            .parse::<u32>()
            .map_err(|_| format!("invalid gid for {}", fields[0]))?;
        let members = fields[3]
            .split(',')
            .filter(|member| !member.is_empty())
            .map(str::to_string)
            .collect();
        groups.insert(
            fields[0].to_string(),
            LocalGroup {
                name: fields[0].to_string(),
                gid,
                members,
            },
        );
    }
    Ok((users, groups))
}

/// The groups named by `spec` that exist on this host, in spec order.
/// Mirrors Go's `existingPermissionGroups`.
pub fn existing_permission_groups(
    spec: &PermissionSpec,
    groups: &HashMap<String, LocalGroup>,
) -> Vec<String> {
    spec.groups
        .iter()
        .filter(|name| groups.contains_key(**name))
        .map(|name| (*name).to_string())
        .collect()
}

/// What account storage this host supports: Btrfs subvolumes and quota when
/// `btrfs` is installed and the home root is a Btrfs filesystem, with a reason
/// otherwise. Mirrors Go's `userStorageCapabilities`.
pub fn user_storage_capabilities(app: &mut App) -> UsersStorageCapability {
    if !app.look_path("btrfs") {
        return UsersStorageCapability {
            reason: redku_i18n::t("Btrfs tools are not installed.").to_string(),
            ..UsersStorageCapability::default()
        };
    }
    let home_root = app.home_root().to_string();
    let result = app.query("stat", &["-f", "-c", "%T", &home_root]);
    if result.code != 0 {
        return UsersStorageCapability {
            reason: redku_i18n::t("Home storage could not be inspected.").to_string(),
            ..UsersStorageCapability::default()
        };
    }
    if result.output.trim() != "btrfs" {
        return UsersStorageCapability {
            reason: redku_i18n::t("Home storage is not Btrfs.").to_string(),
            ..UsersStorageCapability::default()
        };
    }
    UsersStorageCapability {
        subvolumes: true,
        quota: true,
        reason: String::new(),
    }
}

/// The account-management capability, mirroring Go's `usersCapability`: the
/// host's permission groups, the wheel administrator group, and the five
/// account tools must all be present.
pub fn users_capability(app: &mut App) -> UsersCapability {
    let mut capability = UsersCapability {
        supported: false,
        reason: String::new(),
        permissions: Vec::new(),
        storage: UsersStorageCapability::default(),
    };
    let groups = match load_account_db(app.passwd_path(), app.group_path()) {
        Ok((_users, groups)) => groups,
        Err(err) => {
            capability.reason = redku_i18n::tf("Local account data is unavailable: %v", &[&err]);
            capability.storage = user_storage_capabilities(app);
            return capability;
        }
    };
    for spec in PERMISSION_SPECS {
        let available = existing_permission_groups(spec, &groups);
        if available.is_empty() {
            continue;
        }
        capability.permissions.push(UsersPermissionCapability {
            id: spec.id.to_string(),
            label: redku_i18n::t(spec.label).to_string(),
            groups: available,
        });
    }
    if !groups.contains_key("wheel") {
        capability.reason = redku_i18n::t("The administrator group is unavailable.").to_string();
        capability.storage = user_storage_capabilities(app);
        return capability;
    }
    for command in ["chpasswd", "gpasswd", "useradd", "userdel", "usermod"] {
        if !app.look_path(command) {
            capability.reason = redku_i18n::tf(
                "Account management is unavailable because %s is missing.",
                &[&command],
            );
            capability.storage = user_storage_capabilities(app);
            return capability;
        }
    }
    capability.supported = true;
    capability.storage = user_storage_capabilities(app);
    capability
}
