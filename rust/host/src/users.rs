//! Local-account reading, the account-management capability helpers, and
//! the `users` verb itself, mirroring `ryoku/cli/internal/host/users.go`
//! (`localUser`, `localGroup`, `userPermissionSpec`, `loadAccountDB`,
//! `existingPermissionGroups`, `permissionsForUser`,
//! `userStorageCapabilities`, the `usersCapability` JSON types, and the
//! `Users` dispatch with its list/add/delete/set-* subcommands). The
//! `capabilities` verb reads the capability helpers; the `users` verb is
//! the account manager built on the same account database.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use serde::Serialize;

use crate::app::App;
use crate::detect::{detect_init, InitSystem};
use crate::exit::{EXIT_FAILURE, EXIT_OK};
use crate::runner::Stdin;

/// One account as `/etc/passwd` records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUser {
    pub name: String,
    pub full_name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

/// One group as `/etc/group` records it.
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

/// One account as reported by `users list`, mirroring Go's `listedUser`.
#[derive(Serialize)]
struct ListedUser {
    name: String,
    #[serde(rename = "fullName")]
    full_name: String,
    uid: u32,
    role: String,
    permissions: Vec<String>,
    home: String,
    #[serde(rename = "loggedIn")]
    logged_in: bool,
    storage: UsersStorage,
}

/// Per-account storage usage, mirroring Go's `usersStorage`.
#[derive(Serialize)]
struct UsersStorage {
    supported: bool,
    reason: String,
    #[serde(rename = "usedBytes")]
    used_bytes: u64,
    #[serde(rename = "limitBytes")]
    limit_bytes: u64,
}

/// The `users list` response, mirroring Go's `usersList`.
#[derive(Serialize)]
struct UsersList {
    #[serde(rename = "self")]
    self_name: String,
    users: Vec<ListedUser>,
}

/// A successful mutation acknowledgement, mirroring Go's `usersMutationResult`.
#[derive(Serialize)]
struct UsersMutationResult {
    ok: bool,
}

/// A failure body, mirroring the map Go's `usersFail` encodes.
#[derive(Serialize)]
struct UsersError<'a> {
    error: &'a str,
}

/// The `users` verb: local account listing and management. `args[0]` is the
/// verb itself, so the action is `args[1]`, mirroring Go's `Execute` routing.
/// Failures print `{"error": ...}` to stdout (not stderr) and exit 1,
/// mirroring Go's `usersFail`; successes print the JSON body and exit 0.
pub fn users_verb(app: &mut App, args: &[String]) -> i32 {
    let Some(action) = args.get(1) else {
        return users_fail(app, redku_i18n::t("Choose a users action."));
    };
    match action.as_str() {
        "list" => {
            if args.len() != 2 {
                return users_fail(app, redku_i18n::t("users list does not accept arguments."));
            }
            return users_list(app);
        }
        "caps" => {
            if args.len() != 2 {
                return users_fail(app, redku_i18n::t("users caps does not accept arguments."));
            }
            return {
                let capability = users_capability(app);
                users_json(app, &capability)
            };
        }
        "add" | "delete" | "set-role" | "set-perms" | "set-password" | "set-limit" => {
            if app.uid() != 0 {
                return users_fail(
                    app,
                    redku_i18n::t("Administrator authentication is required."),
                );
            }
        }
        _ => return users_fail(app, redku_i18n::t("Unknown users action.")),
    }
    let rest = &args[2..];
    match action.as_str() {
        "add" => users_add(app, rest),
        "delete" => users_delete(app, rest),
        "set-role" => users_set_role(app, rest),
        "set-perms" => users_set_permissions(app, rest),
        "set-password" => users_set_password(app, rest),
        _ => users_set_limit(app, rest),
    }
}

fn users_fail(app: &mut App, message: &str) -> i32 {
    let body = serde_json::to_string(&UsersError { error: message }).unwrap_or_default();
    app.write_stdout_line(&body);
    EXIT_FAILURE
}

fn users_json(app: &mut App, value: &impl Serialize) -> i32 {
    match serde_json::to_string(value) {
        Ok(body) => {
            app.write_stdout_line(&body);
            EXIT_OK
        }
        Err(err) => users_fail(app, &redku_i18n::tf("Encode users response: %v", &[&err])),
    }
}

fn users_ok(app: &mut App) -> i32 {
    users_json(app, &UsersMutationResult { ok: true })
}

fn users_list(app: &mut App) -> i32 {
    let (users, groups) = match load_account_db(app.passwd_path(), app.group_path()) {
        Ok(pair) => pair,
        Err(err) => {
            return users_fail(app, &redku_i18n::tf("Read local accounts: %v", &[&err]));
        }
    };
    let humans = human_users(&users);
    let logged_in = match logged_in_users(app, &humans) {
        Ok(map) => map,
        Err(err) => return users_fail(app, &err),
    };
    let storage_caps = user_storage_capabilities(app);
    let mut result = UsersList {
        self_name: current_user_name(app, &users),
        users: Vec::with_capacity(humans.len()),
    };
    for user in &humans {
        let role = if user_in_group(user, groups.get("wheel")) {
            "admin"
        } else {
            "standard"
        };
        result.users.push(ListedUser {
            name: user.name.clone(),
            full_name: user.full_name.clone(),
            uid: user.uid,
            role: role.to_string(),
            permissions: permissions_for_user(user, &groups),
            home: user.home.clone(),
            logged_in: logged_in.get(&user.name).copied().unwrap_or(false),
            storage: user_storage(app, &user.home, &storage_caps),
        });
    }
    users_json(app, &result)
}

fn users_add(app: &mut App, args: &[String]) -> i32 {
    let (name, full_name, role, permissions, limit) = match parse_users_add(args) {
        Ok(parsed) => parsed,
        Err(err) => return users_fail(app, &err),
    };
    let (users, groups) = match load_account_db(app.passwd_path(), app.group_path()) {
        Ok(pair) => pair,
        Err(err) => {
            return users_fail(app, &redku_i18n::tf("Read local accounts: %v", &[&err]));
        }
    };
    if let Err(err) = validate_new_username(&name, &users) {
        return users_fail(app, &err);
    }
    if groups.contains_key(&name) {
        return users_fail(
            app,
            redku_i18n::t("That username is reserved by an existing system group."),
        );
    }
    if !groups.contains_key("wheel") && role == "admin" {
        return users_fail(
            app,
            redku_i18n::t("The administrator group is unavailable."),
        );
    }
    let mut requested = match resolve_requested_permissions(&permissions, &groups) {
        Ok(r) => r,
        Err(err) => return users_fail(app, &err),
    };
    if role == "admin" {
        requested.insert("admin".to_string());
    } else if requested.contains("admin") {
        return users_fail(
            app,
            redku_i18n::t("A Standard account cannot request the Administrator permission."),
        );
    }
    if let Some(devices) = user_permission("devices") {
        if !existing_permission_groups(devices, &groups).is_empty() {
            requested.insert("devices".to_string());
        }
    }
    let group_names = match groups_for_permissions(&requested, &groups) {
        Ok(names) => names,
        Err(err) => return users_fail(app, &err),
    };
    let home_root = app.home_root().to_string();
    let home = Path::new(&home_root).join(&name);
    let home = home.to_string_lossy().into_owned();
    match fs::symlink_metadata(&home) {
        Ok(_) => {
            return users_fail(
                app,
                redku_i18n::t("That account's home folder already exists."),
            );
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return users_fail(
                app,
                &redku_i18n::tf("Check the new home folder: %v", &[&e.to_string()]),
            );
        }
    }
    let password = match read_user_password(app) {
        Ok(p) => p,
        Err(err) => return users_fail(app, &err),
    };
    let storage_caps = user_storage_capabilities(app);
    if limit > 0 && !storage_caps.quota {
        return users_fail(app, &storage_caps.reason);
    }
    if storage_caps.subvolumes {
        if let Err(err) = ensure_user_quota(app) {
            return users_fail(app, &err);
        }
    }
    let shell = new_account_shell(&users, &current_user_name(app, &users));
    let mut useradd: Vec<String> = vec![
        "--user-group".to_string(),
        "--shell".to_string(),
        shell,
        "--comment".to_string(),
        full_name,
        "--home-dir".to_string(),
        home.clone(),
    ];
    if storage_caps.subvolumes {
        useradd.push("--no-create-home".to_string());
    } else {
        useradd.push("--create-home".to_string());
    }
    if !group_names.is_empty() {
        useradd.push("--groups".to_string());
        useradd.push(group_names.join(","));
    }
    useradd.push(name.clone());
    let useradd_refs: Vec<&str> = useradd.iter().map(String::as_str).collect();
    if let Err(err) = users_run(app, None, "useradd", &useradd_refs) {
        return users_fail(app, &redku_i18n::tf("Create %s: %v", &[&name, &err]));
    }
    let mut created_subvolume = false;
    if storage_caps.subvolumes {
        if let Err(err) = users_run(app, None, "btrfs", &["subvolume", "create", &home]) {
            rollback_added_user(app, &name, &home, false);
            return users_fail(app, &redku_i18n::tf("Create the home storage: %v", &[&err]));
        }
        created_subvolume = true;
    }
    let mut chown_args: Vec<String> = vec![format!("{name}:{name}"), home.clone()];
    if created_subvolume {
        let skeleton = format!("{}/.", path_clean(app.skeleton_dir()));
        if let Err(err) = users_run(app, None, "cp", &["--archive", "--", &skeleton, &home]) {
            rollback_added_user(app, &name, &home, true);
            return users_fail(
                app,
                &redku_i18n::tf("Populate the home folder: %v", &[&err]),
            );
        }
        chown_args = vec![
            "--recursive".to_string(),
            format!("{name}:{name}"),
            home.clone(),
        ];
    }
    let chown_refs: Vec<&str> = chown_args.iter().map(String::as_str).collect();
    if let Err(err) = users_run(app, None, "chown", &chown_refs) {
        rollback_added_user(app, &name, &home, created_subvolume);
        return users_fail(app, &redku_i18n::tf("Set the home owner: %v", &[&err]));
    }
    if let Err(err) = users_run(app, None, "chmod", &["0700", &home]) {
        rollback_added_user(app, &name, &home, created_subvolume);
        return users_fail(app, &redku_i18n::tf("Protect the home folder: %v", &[&err]));
    }
    if limit > 0 {
        if let Err(err) = apply_user_limit(app, &home, limit) {
            rollback_added_user(app, &name, &home, created_subvolume);
            return users_fail(app, &err);
        }
    }
    if let Err(err) = change_user_password(app, &name, &password) {
        rollback_added_user(app, &name, &home, created_subvolume);
        return users_fail(app, &err);
    }
    users_ok(app)
}

fn users_delete(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 2 || (args[1] != "--keep-files" && args[1] != "--erase-files") {
        return users_fail(
            app,
            redku_i18n::t("Use delete <name> with --keep-files or --erase-files."),
        );
    }
    let name = &args[0];
    let (users, groups, target) = match require_human_user(app, name) {
        Ok(found) => found,
        Err(err) => return users_fail(app, &err),
    };
    if &current_user_name(app, &users) == name {
        return users_fail(app, redku_i18n::t("You cannot delete your own account."));
    }
    if user_in_group(&target, groups.get("wheel")) && administrator_count(&users, &groups) <= 1 {
        return users_fail(
            app,
            redku_i18n::t("You cannot delete the last Administrator account."),
        );
    }
    let logged_in = match logged_in_users(app, &human_users(&users)) {
        Ok(map) => map,
        Err(err) => return users_fail(app, &err),
    };
    if logged_in.get(name).copied().unwrap_or(false) {
        return users_fail(
            app,
            &redku_i18n::tf(
                "Sign out %s before deleting the account.",
                &[&name.as_str()],
            ),
        );
    }
    if !is_managed_home(app, &target) {
        return users_fail(
            app,
            redku_i18n::t("This account does not use a managed home folder."),
        );
    }
    if args[1] == "--keep-files" {
        let home_root = app.home_root().to_string();
        let archive_root = Path::new(&home_root).join(".removed");
        let archive = archive_root
            .join(format!("{}-{}", name, app.today()))
            .to_string_lossy()
            .into_owned();
        match fs::symlink_metadata(&archive) {
            Ok(_) => {
                return users_fail(
                    app,
                    redku_i18n::t("An archived home with today's name already exists."),
                );
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return users_fail(
                    app,
                    &redku_i18n::tf("Check the archived home: %v", &[&e.to_string()]),
                );
            }
        }
        let archive_root = archive_root.to_string_lossy().into_owned();
        if let Err(err) = users_run(app, None, "install", &["-d", "-m", "0700", &archive_root]) {
            return users_fail(
                app,
                &redku_i18n::tf("Prepare the archived homes folder: %v", &[&err]),
            );
        }
        if let Err(err) = users_run(app, None, "mv", &["--", &target.home, &archive]) {
            return users_fail(app, &redku_i18n::tf("Archive the home folder: %v", &[&err]));
        }
        if let Err(err) = users_run(app, None, "userdel", &[name.as_str()]) {
            let _ = users_run(app, None, "mv", &["--", &archive, &target.home]);
            return users_fail(
                app,
                &redku_i18n::tf("Delete %s: %v", &[&name.as_str(), &err]),
            );
        }
        drop_snapshot_reader(app, name);
        return users_ok(app);
    }
    if is_btrfs_subvolume(app, &target.home) {
        if let Err(err) = users_run(app, None, "userdel", &[name.as_str()]) {
            return users_fail(
                app,
                &redku_i18n::tf("Delete %s: %v", &[&name.as_str(), &err]),
            );
        }
        drop_snapshot_reader(app, name);
        if let Err(err) = users_run(app, None, "btrfs", &["subvolume", "delete", &target.home]) {
            return users_fail(app, &redku_i18n::tf("Erase the home storage: %v", &[&err]));
        }
        return users_ok(app);
    }
    if let Err(err) = users_run(app, None, "userdel", &["--remove", name.as_str()]) {
        return users_fail(
            app,
            &redku_i18n::tf("Delete %s: %v", &[&name.as_str(), &err]),
        );
    }
    drop_snapshot_reader(app, name);
    users_ok(app)
}

// snapper refuses every command, cleanup included, while ALLOW_USERS names an
// account that no longer exists
fn drop_snapshot_reader(app: &App, name: &str) {
    let path = app.snapper_root_config();
    let metadata = match fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        _ => return,
    };
    let data = match fs::read_to_string(path) {
        Ok(d) => d,
        Err(_) => return,
    };
    let mut lines: Vec<String> = data.split('\n').map(str::to_string).collect();
    let mut changed = false;
    for line in lines.iter_mut() {
        let Some(value) = line.trim().strip_prefix("ALLOW_USERS=") else {
            continue;
        };
        let readers: Vec<&str> = value.trim_matches('"').split_whitespace().collect();
        let kept: Vec<&str> = readers
            .iter()
            .filter(|reader| **reader != name)
            .copied()
            .collect();
        if kept.len() != readers.len() {
            *line = format!("ALLOW_USERS=\"{}\"", kept.join(" "));
            changed = true;
        }
    }
    if changed {
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.permissions().mode() & 0o777
        };
        #[cfg(not(unix))]
        let mode = 0o644;
        let _ = replace_file(path, &lines.join("\n"), mode);
    }
}

fn users_set_role(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 2 || (args[1] != "admin" && args[1] != "standard") {
        return users_fail(
            app,
            redku_i18n::t("Use set-role <name> admin or set-role <name> standard."),
        );
    }
    let (users, groups, target) = match require_human_user(app, &args[0]) {
        Ok(found) => found,
        Err(err) => return users_fail(app, &err),
    };
    let Some(wheel) = groups.get("wheel") else {
        return users_fail(
            app,
            redku_i18n::t("The administrator group is unavailable."),
        );
    };
    let is_admin = user_in_group(&target, Some(wheel));
    if args[1] == "admin" {
        if !is_admin {
            if let Err(err) = users_run(
                app,
                None,
                "usermod",
                &["--append", "--groups", "wheel", &target.name],
            ) {
                return users_fail(
                    app,
                    &redku_i18n::tf("Make %s an Administrator: %v", &[&target.name, &err]),
                );
            }
        }
        return users_ok(app);
    }
    if is_admin && administrator_count(&users, &groups) <= 1 {
        return users_fail(
            app,
            redku_i18n::t("You cannot demote the last Administrator account."),
        );
    }
    if is_admin {
        if let Err(err) = users_run(app, None, "gpasswd", &["--delete", &target.name, "wheel"]) {
            return users_fail(
                app,
                &redku_i18n::tf("Make %s a Standard account: %v", &[&target.name, &err]),
            );
        }
    }
    users_ok(app)
}

fn users_set_permissions(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 2 {
        return users_fail(app, redku_i18n::t("Use set-perms <name> <id,id,...>."));
    }
    let ids = match parse_permission_list(&args[1]) {
        Ok(ids) => ids,
        Err(err) => return users_fail(app, &err),
    };
    let (users, groups, target) = match require_human_user(app, &args[0]) {
        Ok(found) => found,
        Err(err) => return users_fail(app, &err),
    };
    let desired = match resolve_requested_permissions(&ids, &groups) {
        Ok(d) => d,
        Err(err) => return users_fail(app, &err),
    };
    if user_in_group(&target, groups.get("wheel"))
        && !desired.contains("admin")
        && administrator_count(&users, &groups) <= 1
    {
        return users_fail(
            app,
            redku_i18n::t(
                "You cannot remove Administrator access from the last Administrator account.",
            ),
        );
    }
    for spec in PERMISSION_SPECS {
        let available = existing_permission_groups(spec, &groups);
        for group_name in &available {
            let member = user_in_group(&target, groups.get(group_name));
            let wanted = desired.contains(spec.id);
            if wanted && !member {
                if let Err(err) = users_run(
                    app,
                    None,
                    "usermod",
                    &["--append", "--groups", group_name, &target.name],
                ) {
                    return users_fail(
                        app,
                        &redku_i18n::tf("Add %s permission: %v", &[&spec.label, &err]),
                    );
                }
            }
            if !wanted && member {
                if let Err(err) = users_run(
                    app,
                    None,
                    "gpasswd",
                    &["--delete", &target.name, group_name],
                ) {
                    return users_fail(
                        app,
                        &redku_i18n::tf("Remove %s permission: %v", &[&spec.label, &err]),
                    );
                }
            }
        }
    }
    users_ok(app)
}

fn users_set_password(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 1 {
        return users_fail(
            app,
            redku_i18n::t("Use set-password <name> and provide the password on standard input."),
        );
    }
    let (_, _, target) = match require_human_user(app, &args[0]) {
        Ok(found) => found,
        Err(err) => return users_fail(app, &err),
    };
    let password = match read_user_password(app) {
        Ok(p) => p,
        Err(err) => return users_fail(app, &err),
    };
    if let Err(err) = change_user_password(app, &target.name, &password) {
        return users_fail(app, &err);
    }
    users_ok(app)
}

fn users_set_limit(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 2 {
        return users_fail(app, redku_i18n::t("Use set-limit <name> <bytes|0>."));
    }
    let limit = match parse_bytes(&args[1]) {
        Ok(l) => l,
        Err(err) => return users_fail(app, &err),
    };
    let (_, _, target) = match require_human_user(app, &args[0]) {
        Ok(found) => found,
        Err(err) => return users_fail(app, &err),
    };
    if !is_managed_home(app, &target) {
        return users_fail(
            app,
            redku_i18n::t("This account does not use a managed home folder."),
        );
    }
    let caps = user_storage_capabilities(app);
    if !caps.quota {
        return users_fail(app, &caps.reason);
    }
    if !is_btrfs_subvolume(app, &target.home) {
        return users_fail(
            app,
            redku_i18n::t("This account's home folder is not its own Btrfs subvolume, so it cannot have a storage limit."),
        );
    }
    if let Err(err) = ensure_user_quota(app) {
        return users_fail(app, &err);
    }
    if let Err(err) = apply_user_limit(app, &target.home, limit) {
        return users_fail(app, &err);
    }
    users_ok(app)
}

fn parse_users_add(args: &[String]) -> Result<(String, String, String, Vec<String>, u64), String> {
    if args.len() < 5 {
        return Err(redku_i18n::t(
            "Use add <name> --full-name <name> --role admin|standard [--perm id]... [--limit bytes].",
        )
        .to_string());
    }
    let name = args[0].clone();
    let mut full_name = String::new();
    let mut role = String::new();
    let mut permissions: Vec<String> = Vec::new();
    let mut limit: u64 = 0;
    let (mut seen_full_name, mut seen_role, mut seen_limit) = (false, false, false);
    let mut index = 1;
    while index < args.len() {
        let flag = &args[index];
        if index + 1 >= args.len() {
            return Err(redku_i18n::tf("%s needs a value.", &[&flag.as_str()]));
        }
        let value = &args[index + 1];
        match flag.as_str() {
            "--full-name" => {
                if seen_full_name {
                    return Err(redku_i18n::t("--full-name can be used only once.").to_string());
                }
                seen_full_name = true;
                full_name = value.clone();
            }
            "--role" => {
                if seen_role {
                    return Err(redku_i18n::t("--role can be used only once.").to_string());
                }
                seen_role = true;
                role = value.clone();
            }
            "--perm" => permissions.push(value.clone()),
            "--limit" => {
                if seen_limit {
                    return Err(redku_i18n::t("--limit can be used only once.").to_string());
                }
                let parsed = parse_bytes(value)?;
                seen_limit = true;
                limit = parsed;
            }
            _ => {
                return Err(redku_i18n::tf("Unknown add option %s.", &[&flag.as_str()]));
            }
        }
        index += 2;
    }
    if !seen_full_name || !seen_role || (role != "admin" && role != "standard") {
        return Err(
            redku_i18n::t("Add requires --full-name and --role admin|standard.").to_string(),
        );
    }
    if full_name.contains([',', ':', '\r', '\n', '\0']) {
        return Err(redku_i18n::t("The full name contains an unsupported character.").to_string());
    }
    Ok((name, full_name, role, permissions, limit))
}

fn parse_permission_list(value: &str) -> Result<Vec<String>, String> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for part in value.split(',') {
        if part.is_empty() || !seen.insert(part.to_string()) {
            return Err(redku_i18n::t(
                "Permissions must be a comma-separated list without empty or repeated values.",
            )
            .to_string());
        }
        parts.push(part.to_string());
    }
    Ok(parts)
}

fn parse_bytes(value: &str) -> Result<u64, String> {
    let valid = !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_digit())
        && (value.len() == 1 || !value.starts_with('0'));
    if !valid {
        return Err(
            redku_i18n::t("Storage limits must be whole bytes, or 0 for no limit.").to_string(),
        );
    }
    value
        .parse::<u64>()
        .map_err(|_| redku_i18n::t("Storage limit is too large.").to_string())
}

/// The Go username pattern `^[a-z_][a-z0-9_-]{0,31}$` as a hand check.
fn valid_username_syntax(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first == '_' => {}
        _ => return false,
    }
    name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

const RESERVED_USERNAMES: &[&str] = &[
    "_apt",
    "backup",
    "bin",
    "daemon",
    "games",
    "irc",
    "list",
    "lp",
    "mail",
    "man",
    "news",
    "nfsnobody",
    "nobody",
    "proxy",
    "root",
    "sync",
    "sys",
    "systemd-coredump",
    "uucp",
    "www-data",
];

fn validate_new_username(name: &str, users: &[LocalUser]) -> Result<(), String> {
    if !valid_username_syntax(name) {
        return Err(redku_i18n::t(
            "Usernames must start with a lowercase letter or underscore and use at most 32 lowercase letters, numbers, underscores, or hyphens.",
        )
        .to_string());
    }
    if RESERVED_USERNAMES.contains(&name) {
        return Err(redku_i18n::t("That username is reserved by the system.").to_string());
    }
    for user in users {
        if user.name == name {
            return Err(redku_i18n::tf(
                "A local account named %s already exists.",
                &[&name],
            ));
        }
    }
    Ok(())
}

fn resolve_requested_permissions(
    ids: &[String],
    groups: &HashMap<String, LocalGroup>,
) -> Result<HashSet<String>, String> {
    let mut requested = HashSet::new();
    for id in ids {
        let Some(spec) = user_permission(id) else {
            return Err(redku_i18n::tf("Unknown permission %s.", &[&id.as_str()]));
        };
        if requested.contains(id) {
            return Err(redku_i18n::tf(
                "Permission %s was provided more than once.",
                &[&id.as_str()],
            ));
        }
        if existing_permission_groups(spec, groups).is_empty() {
            return Err(redku_i18n::tf(
                "Permission %s is unavailable on this system.",
                &[&id.as_str()],
            ));
        }
        requested.insert(id.clone());
    }
    Ok(requested)
}

fn user_permission(id: &str) -> Option<&'static PermissionSpec> {
    PERMISSION_SPECS.iter().find(|spec| spec.id == id)
}

fn groups_for_permissions(
    requested: &HashSet<String>,
    groups: &HashMap<String, LocalGroup>,
) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = Vec::new();
    for spec in PERMISSION_SPECS {
        if !requested.contains(spec.id) {
            continue;
        }
        let available = existing_permission_groups(spec, groups);
        if available.is_empty() {
            return Err(redku_i18n::tf(
                "Permission %s is unavailable on this system.",
                &[&spec.id],
            ));
        }
        names.extend(available);
    }
    names.sort();
    Ok(names)
}

fn permissions_for_user(user: &LocalUser, groups: &HashMap<String, LocalGroup>) -> Vec<String> {
    let mut permissions = Vec::new();
    for spec in PERMISSION_SPECS {
        let available = existing_permission_groups(spec, groups);
        if available.is_empty() {
            continue;
        }
        if available
            .iter()
            .all(|name| user_in_group(user, groups.get(name)))
        {
            permissions.push(spec.id.to_string());
        }
    }
    permissions
}

fn human_users(users: &[LocalUser]) -> Vec<LocalUser> {
    let mut humans: Vec<LocalUser> = users
        .iter()
        .filter(|user| {
            user.uid >= 1000
                && user.uid != 65534
                && Path::new(&user.home).is_absolute()
                && real_login_shell(&user.shell)
        })
        .cloned()
        .collect();
    humans.sort_by(|left, right| left.name.cmp(&right.name));
    humans
}

fn real_login_shell(shell: &str) -> bool {
    if !Path::new(shell).is_absolute() {
        return false;
    }
    let base = path_base(shell);
    base != "false" && base != "nologin"
}

/// `filepath.Base`: the last path element (`"/"` → `"/"`, `""` → `"."`).
fn path_base(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.starts_with('/') { "/" } else { "." };
    }
    match trimmed.rfind('/') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

/// Lexical `filepath.Clean` for the paths the users verb compares.
fn path_clean(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            _ => parts.push(part),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

// the installer gives every account it creates the same login shell, so an
// account added later follows the administrator adding it
fn new_account_shell(users: &[LocalUser], caller: &str) -> String {
    for user in users {
        if user.name != caller || !real_login_shell(&user.shell) {
            continue;
        }
        if let Ok(info) = fs::metadata(&user.shell) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                if info.is_file() && info.permissions().mode() & 0o111 != 0 {
                    return user.shell.clone();
                }
            }
        }
    }
    "/bin/bash".to_string()
}

fn user_in_group(user: &LocalUser, group: Option<&LocalGroup>) -> bool {
    match group {
        Some(group) => user.gid == group.gid || group.members.contains(&user.name),
        None => false,
    }
}

fn administrator_count(users: &[LocalUser], groups: &HashMap<String, LocalGroup>) -> usize {
    human_users(users)
        .iter()
        .filter(|user| user_in_group(user, groups.get("wheel")))
        .count()
}

fn current_user_name(app: &App, users: &[LocalUser]) -> String {
    if let Ok(uid) = app.getenv("PKEXEC_UID").parse::<i64>() {
        for user in users {
            if i64::from(user.uid) == uid {
                return user.name.clone();
            }
        }
    }
    for key in ["SUDO_USER", "USER"] {
        let name = app.getenv(key);
        if users.iter().any(|user| user.name == name) {
            return name;
        }
    }
    for user in users {
        if user.uid == app.uid() {
            return user.name.clone();
        }
    }
    String::new()
}

/// `(accounts, groups, target)` from a successful [`require_human_user`].
type HumanUserLookup = (Vec<LocalUser>, HashMap<String, LocalGroup>, LocalUser);

fn require_human_user(app: &App, name: &str) -> Result<HumanUserLookup, String> {
    if !valid_username_syntax(name) {
        return Err(redku_i18n::t("Invalid username.").to_string());
    }
    let (users, groups) = load_account_db(app.passwd_path(), app.group_path())
        .map_err(|err| redku_i18n::tf("Read local accounts: %v", &[&err]))?;
    for user in human_users(&users) {
        if user.name == name {
            return Ok((users, groups, user));
        }
    }
    Err(redku_i18n::tf(
        "No managed local account named %s exists.",
        &[&name],
    ))
}

fn is_managed_home(app: &App, user: &LocalUser) -> bool {
    let expected = path_clean(&format!("{}/{}", path_clean(app.home_root()), user.name));
    path_clean(&user.home) == expected
}

fn logged_in_users(app: &mut App, humans: &[LocalUser]) -> Result<HashMap<String, bool>, String> {
    let mut logged_in: HashMap<String, bool> = HashMap::new();
    let init = detect_init(app)?;
    if init == InitSystem::Systemd {
        let result = users_query(
            app,
            "loginctl",
            &["list-users", "--no-legend", "--no-pager"],
        );
        if result.code != 0 {
            return Err(redku_i18n::t("Check signed-in users: loginctl failed.").to_string());
        }
        for line in result.output.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() >= 2 {
                logged_in.insert(fields[1].to_string(), true);
            }
        }
        return Ok(logged_in);
    }
    if !app.look_path("ps") {
        return Err(redku_i18n::t("Check signed-in users: ps is unavailable.").to_string());
    }
    let result = users_query(app, "who", &[]);
    if result.code != 0 {
        return Err(redku_i18n::t("Check signed-in users: who failed.").to_string());
    }
    for line in result.output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if !fields.is_empty() {
            logged_in.insert(fields[0].to_string(), true);
        }
    }
    for user in humans {
        if logged_in.get(&user.name).copied().unwrap_or(false) {
            continue;
        }
        let processes = users_query(app, "ps", &["-u", &user.name, "-o", "pid="]);
        if processes.code == 0 && !processes.output.trim().is_empty() {
            logged_in.insert(user.name.clone(), true);
        }
    }
    Ok(logged_in)
}

fn user_storage(app: &mut App, home: &str, caps: &UsersStorageCapability) -> UsersStorage {
    if !caps.subvolumes {
        return UsersStorage {
            supported: false,
            reason: caps.reason.clone(),
            used_bytes: 0,
            limit_bytes: 0,
        };
    }
    let mut qgroup_id = String::new();
    let subvolume = users_query(app, "btrfs", &["subvolume", "show", home]);
    if subvolume.code == 0 {
        qgroup_id = btrfs_subvolume_qgroup(&subvolume.output);
    }
    if qgroup_id.is_empty() {
        let home_root = app.home_root().to_string();
        let subvolumes = users_query(app, "btrfs", &["subvolume", "list", "-o", &home_root]);
        if subvolumes.code == 0 {
            qgroup_id = listed_btrfs_subvolume_qgroup(&subvolumes.output, path_base(home));
        }
    }
    if qgroup_id.is_empty() {
        return UsersStorage {
            supported: false,
            reason: redku_i18n::t(
                "Storage limits need this home folder to be its own Btrfs subvolume.",
            )
            .to_string(),
            used_bytes: 0,
            limit_bytes: 0,
        };
    }
    let mut storage = UsersStorage {
        supported: true,
        reason: String::new(),
        used_bytes: 0,
        limit_bytes: 0,
    };
    let home_root = app.home_root().to_string();
    let result = users_query(
        app,
        "btrfs",
        &["qgroup", "show", "--raw", "-re", &home_root],
    );
    if result.code == 0 {
        let (used, limit, ok) = parse_qgroup_usage(&result.output, &qgroup_id);
        if ok {
            storage.used_bytes = used;
            storage.limit_bytes = limit;
            return storage;
        }
    }
    let result = users_query(app, "btrfs", &["filesystem", "du", "--raw", home]);
    if result.code == 0 {
        let (used, ok) = parse_btrfs_du(&result.output);
        if ok {
            storage.used_bytes = used;
            return storage;
        }
    }
    storage.reason = redku_i18n::t("Home storage usage is unavailable.").to_string();
    storage
}

fn btrfs_subvolume_qgroup(output: &str) -> String {
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() == 3 && fields[0] == "Subvolume" && fields[1] == "ID:" {
            if let Ok(id) = fields[2].parse::<u64>() {
                return format!("0/{id}");
            }
        }
    }
    String::new()
}

fn listed_btrfs_subvolume_qgroup(output: &str, name: &str) -> String {
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 || fields[0] != "ID" {
            continue;
        }
        if path_base(fields[fields.len() - 1]) != name {
            continue;
        }
        if let Ok(id) = fields[1].parse::<u64>() {
            return format!("0/{id}");
        }
    }
    String::new()
}

fn parse_qgroup_usage(output: &str, qgroup_id: &str) -> (u64, u64, bool) {
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[0] != qgroup_id {
            continue;
        }
        let used = match fields[1].parse::<u64>() {
            Ok(u) => u,
            Err(_) => continue,
        };
        let limit = if fields[3] == "none" || fields[3] == "-" {
            0
        } else {
            match fields[3].parse::<u64>() {
                Ok(l) => l,
                Err(_) => continue,
            }
        };
        return (used, limit, true);
    }
    (0, 0, false)
}

fn parse_btrfs_du(output: &str) -> (u64, bool) {
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() {
            continue;
        }
        if let Ok(used) = fields[0].parse::<u64>() {
            return (used, true);
        }
    }
    (0, false)
}

fn ensure_user_quota(app: &mut App) -> Result<(), String> {
    let home_root = app.home_root().to_string();
    if users_query(app, "btrfs", &["qgroup", "show", &home_root]).code == 0 {
        return Ok(());
    }
    users_run(app, None, "btrfs", &["quota", "enable", &home_root])
        .map_err(|err| redku_i18n::tf("Enable home storage limits: %v", &[&err]))
}

fn apply_user_limit(app: &mut App, home: &str, limit: u64) -> Result<(), String> {
    let value = if limit == 0 {
        "none".to_string()
    } else {
        limit.to_string()
    };
    users_run(app, None, "btrfs", &["qgroup", "limit", &value, home])
        .map_err(|err| redku_i18n::tf("Set the home storage limit: %v", &[&err]))
}

fn is_btrfs_subvolume(app: &mut App, path: &str) -> bool {
    if !app.look_path("btrfs") {
        return false;
    }
    users_query(app, "btrfs", &["subvolume", "show", path]).code == 0
}

fn change_user_password(app: &mut App, name: &str, password: &str) -> Result<(), String> {
    let input = format!("{name}:{password}\n");
    users_run(app, Some(input.as_bytes()), "chpasswd", &[])
        .map_err(|err| redku_i18n::tf("Set the password for %s: %v", &[&name, &err]))
}

// the caller may keep stdin open after the password line, so stop at the newline
fn read_user_password(app: &mut App) -> Result<String, String> {
    let mut data: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    let stdin = app.stdin();
    while data.len() < 4098 {
        match stdin.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                data.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(redku_i18n::tf("Read the password: %v", &[&e.to_string()]));
            }
        }
    }
    if data.len() > 4096 {
        return Err(redku_i18n::t("The password is too long.").to_string());
    }
    let mut value = String::from_utf8_lossy(&data).into_owned();
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    if value.is_empty() {
        return Err(redku_i18n::t("The password cannot be empty.").to_string());
    }
    if value.contains([':', '\r', '\n', '\0']) {
        return Err(
            redku_i18n::t("The password must be one line and cannot contain a colon.").to_string(),
        );
    }
    Ok(value)
}

fn rollback_added_user(app: &mut App, name: &str, home: &str, subvolume: bool) {
    if subvolume {
        let _ = users_run(app, None, "userdel", &[name]);
        let _ = users_run(app, None, "btrfs", &["subvolume", "delete", home]);
        return;
    }
    let _ = users_run(app, None, "userdel", &["--remove", name]);
}

/// Mirrors Go's `usersQuery`: a capture run whose stdin is the app's. In
/// production that reader is the process stdin `App::query` already
/// inherits, and no query consumes it, so `query` is the same seam.
fn users_query(app: &mut App, name: &str, args: &[&str]) -> crate::runner::Result {
    app.query(name, args)
}

fn users_run(app: &mut App, stdin: Option<&[u8]>, name: &str, args: &[&str]) -> Result<(), String> {
    let stdin = match stdin {
        Some(bytes) => Stdin::Pipe(bytes.to_vec()),
        None => Stdin::Null,
    };
    let result = app.run_discarding(name, args, stdin);
    if result.code != 0 {
        return Err(format!("{name} exited with status {}", result.code));
    }
    Ok(())
}

/// Replaces `path` whole, atomically, at the given mode, mirroring Go's
/// `replaceFile`.
fn replace_file(path: &str, body: &str, mode: u32) -> Result<(), String> {
    use std::io::Write as _;
    let path_obj = Path::new(path);
    let dir = path_obj.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp_path = {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        dir.join(format!(".redku-users-{}-{}", std::process::id(), n))
    };
    let result = (|| -> Result<(), String> {
        {
            let mut file = fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
            file.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode))
                .map_err(|e| e.to_string())?;
        }
        fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}
#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use serde::Deserialize;

    use super::*;
    use crate::exit::{EXIT_FAILURE, EXIT_OK};
    use crate::runner::{Command, Result, Stdin};
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    const USERS_PASSWD_FIXTURE: &str = "root:x:0:0:root:/root:/bin/bash\ndaemon:x:2:2:daemon:/sbin:/usr/bin/nologin\nalice:x:1000:1000:Alice Example,,,:/home/alice:/bin/bash\nbob:x:1001:1001:Bob Example:/home/bob:/bin/zsh\nnobody:x:65534:65534:Nobody:/:/usr/bin/nologin\n";

    const USERS_GROUP_FIXTURE: &str = "root:x:0:\nwheel:x:10:alice\nalice:x:1000:\nbob:x:1001:\ninput:x:97:alice,bob\nkvm:x:992:bob\ndocker:x:991:\n";

    fn users_args(sub: &[&str]) -> Vec<String> {
        std::iter::once("users")
            .chain(sub.iter().copied())
            .map(String::from)
            .collect()
    }

    fn write_users_fixtures() -> (PathBuf, PathBuf) {
        let dir = temp_dir("users-fixtures");
        let passwd_path = dir.join("passwd");
        let group_path = dir.join("group");
        write_mode(&passwd_path, USERS_PASSWD_FIXTURE.as_bytes(), 0o600);
        write_mode(&group_path, USERS_GROUP_FIXTURE.as_bytes(), 0o600);
        (passwd_path, group_path)
    }

    /// Writes `body` to `path` with an explicit mode, mirroring Go's
    /// `os.WriteFile(path, body, mode)` in the fixtures.
    fn write_mode(path: &Path, body: &[u8], mode: u32) {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true).mode(mode);
        let mut file = opts.open(path).expect("open fixture");
        use std::io::Write as _;
        file.write_all(body).expect("write fixture");
    }

    #[derive(Deserialize, Debug)]
    #[allow(dead_code)]
    struct StorageOut {
        supported: bool,
        reason: String,
        #[serde(rename = "usedBytes")]
        used_bytes: u64,
        #[serde(rename = "limitBytes")]
        limit_bytes: u64,
    }

    #[derive(Deserialize, Debug)]
    #[allow(dead_code)]
    struct ListedUserOut {
        name: String,
        #[serde(rename = "fullName")]
        full_name: String,
        uid: u32,
        role: String,
        permissions: Vec<String>,
        home: String,
        #[serde(rename = "loggedIn")]
        logged_in: bool,
        storage: StorageOut,
    }

    #[derive(Deserialize, Debug)]
    struct UsersListOut {
        #[serde(rename = "self")]
        self_name: String,
        users: Vec<ListedUserOut>,
    }

    #[test]
    fn users_list_parses_local_accounts() {
        let (passwd_path, group_path) = write_users_fixtures();
        let (mut app, stdout, stderr) = test_app(
            FakeRunner::new(),
            &[("REDKU_HOST_INIT", "systemd"), ("USER", "bob")],
        );
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_uid(1001);
        assert_eq!(
            users_verb(&mut app, &users_args(&["list"])),
            EXIT_OK,
            "output = {}",
            stdout.text()
        );
        let result: UsersListOut = serde_json::from_str(&stdout.text()).unwrap();
        assert_eq!(result.self_name, "bob");
        assert_eq!(result.users.len(), 2, "{:?}", result.users);
        let alice = &result.users[0];
        assert_eq!(alice.name, "alice");
        assert_eq!(alice.full_name, "Alice Example");
        assert_eq!(alice.uid, 1000);
        assert_eq!(alice.role, "admin");
        assert_eq!(alice.permissions, ["admin", "devices"]);
        let bob = &result.users[1];
        assert_eq!(bob.name, "bob");
        assert_eq!(bob.role, "standard");
        assert_eq!(bob.permissions, ["devices", "virtualization"]);
        assert_eq!(stderr.text(), "");
    }

    #[test]
    fn permission_mapping_skips_missing_groups() {
        let (passwd_path, group_path) = write_users_fixtures();
        let (users, groups) = load_account_db(
            &passwd_path.to_string_lossy(),
            &group_path.to_string_lossy(),
        )
        .unwrap();
        let bob = users.iter().find(|u| u.name == "bob").unwrap();
        let devices = user_permission("devices").unwrap();
        assert_eq!(existing_permission_groups(devices, &groups), ["input"]);
        let virtualization = user_permission("virtualization").unwrap();
        assert_eq!(existing_permission_groups(virtualization, &groups), ["kvm"]);
        assert_eq!(
            permissions_for_user(bob, &groups),
            ["devices", "virtualization"]
        );
    }

    #[test]
    fn qgroup_usage_uses_the_home_subvolume() {
        let show = "Name: alice\nSubvolume ID: 258\nParent ID: 5\n";
        let qgroups = "qgroupid rfer excl max_rfer max_excl\n0/5 999 999 none none\n0/258 4096 3072 1073741824 none\n";
        let id = btrfs_subvolume_qgroup(show);
        assert_eq!(id, "0/258");
        let listed =
            "ID 257 gen 9 top level 5 path @home/bob\nID 258 gen 10 top level 5 path @home/alice\n";
        assert_eq!(listed_btrfs_subvolume_qgroup(listed, "alice"), id);
        let (used, limit, ok) = parse_qgroup_usage(qgroups, &id);
        assert!(ok && used == 4096 && limit == 1_073_741_824);
    }

    #[test]
    fn users_validation() {
        for name in [
            "Upper",
            "two words",
            "-dash",
            &"a".repeat(33),
            "root",
            "nobody",
        ] {
            assert!(
                validate_new_username(name, &[]).is_err(),
                "validate_new_username({name:?}) succeeded"
            );
        }
        validate_new_username("valid_name-2", &[]).unwrap();
        let invalid_adds: &[&[&str]] = &[
            &["alice", "--full-name", "Alice"],
            &["alice", "--full-name", "Alice", "--role", "owner"],
            &[
                "alice",
                "--full-name",
                "Alice",
                "--role",
                "admin",
                "--limit",
                "-1",
            ],
            &[
                "alice",
                "--full-name",
                "Alice",
                "--role",
                "admin",
                "--unknown",
                "x",
            ],
        ];
        for args in invalid_adds {
            let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            assert!(
                parse_users_add(&args).is_err(),
                "parse_users_add({args:?}) succeeded"
            );
        }
        for value in ["-1", "+1", "1.5", "01", "18446744073709551616"] {
            assert!(
                parse_bytes(value).is_err(),
                "parse_bytes({value:?}) succeeded"
            );
        }
    }

    #[test]
    fn users_rejects_malformed_argv() {
        let cases: &[&[&str]] = &[
            &[],
            &["list", "extra"],
            &["caps", "extra"],
            &["delete", "alice"],
            &["delete", "alice", "--all-files"],
            &["set-role", "alice", "owner"],
            &["set-perms", "alice"],
            &["set-password", "alice", "password"],
            &["set-limit", "alice", "-1"],
        ];
        for args in cases {
            let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
            app.set_uid(0);
            assert_eq!(
                users_verb(&mut app, &users_args(args)),
                EXIT_FAILURE,
                "Users({args:?})"
            );
            let failure: serde_json::Value = serde_json::from_str(&stdout.text())
                .unwrap_or_else(|e| panic!("output = {:?}, error = {e}", stdout.text()));
            let message = failure.get("error").and_then(|v| v.as_str()).unwrap_or("");
            assert!(!message.is_empty(), "output = {:?}", stdout.text());
        }
    }

    #[test]
    fn users_refuses_last_administrator_demotion() {
        let (passwd_path, group_path) = write_users_fixtures();
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_uid(0);
        assert_eq!(
            users_verb(&mut app, &users_args(&["set-role", "alice", "standard"])),
            EXIT_FAILURE
        );
        assert!(
            stdout.text().contains("last Administrator"),
            "{}",
            stdout.text()
        );
    }

    #[test]
    fn users_refuses_self_delete() {
        let (passwd_path, group_path) = write_users_fixtures();
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[("PKEXEC_UID", "1000")]);
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_uid(0);
        assert_eq!(
            users_verb(&mut app, &users_args(&["delete", "alice", "--erase-files"])),
            EXIT_FAILURE
        );
        assert!(stdout.text().contains("own account"), "{}", stdout.text());
    }

    #[test]
    fn users_refuses_logged_in_delete() {
        let (passwd_path, group_path) = write_users_fixtures();
        let runner = FakeRunner::new();
        runner.set_answer(|command: &Command| {
            if command.name == "loginctl" {
                Result {
                    code: 0,
                    output: "1001 bob\n".to_string(),
                    ..Result::default()
                }
            } else {
                Result::default()
            }
        });
        let (mut app, stdout, _) = test_app(
            runner.clone(),
            &[("PKEXEC_UID", "1000"), ("REDKU_HOST_INIT", "systemd")],
        );
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_uid(0);
        assert_eq!(
            users_verb(&mut app, &users_args(&["delete", "bob", "--erase-files"])),
            EXIT_FAILURE
        );
        assert!(stdout.text().contains("Sign out bob"), "{}", stdout.text());
        for command in runner.commands() {
            assert_ne!(command.name, "userdel", "userdel ran for a signed-in user");
        }
    }

    // A deleted account left in ALLOW_USERS makes snapper refuse every
    // command, so snapshot cleanup fails for everyone until the name goes.
    #[test]
    fn users_delete_drops_snapshot_reader() {
        let (passwd_path, group_path) = write_users_fixtures();
        let runner = FakeRunner::new();
        runner.set_answer(|command: &Command| {
            if command.name == "loginctl" {
                Result {
                    code: 0,
                    output: "1000 alice\n".to_string(),
                    ..Result::default()
                }
            } else {
                Result::default()
            }
        });
        let (mut app, stdout, _) = test_app(
            runner,
            &[("PKEXEC_UID", "1000"), ("REDKU_HOST_INIT", "systemd")],
        );
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_uid(0);
        let config = temp_dir("users-snapper").join("root");
        write_mode(
            &config,
            b"SUBVOLUME=\"/\"\nALLOW_USERS=\"alice bob\"\nSYNC_ACL=\"yes\"\n",
            0o640,
        );
        app.set_snapper_root_config(config.to_string_lossy().into_owned());
        assert_eq!(
            users_verb(&mut app, &users_args(&["delete", "bob", "--erase-files"])),
            EXIT_OK,
            "output = {}",
            stdout.text()
        );
        let body = fs::read_to_string(&config).unwrap();
        assert_eq!(
            body,
            "SUBVOLUME=\"/\"\nALLOW_USERS=\"alice\"\nSYNC_ACL=\"yes\"\n"
        );
        let mode = fs::metadata(&config).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[test]
    fn users_password_travels_on_stdin() {
        let (passwd_path, group_path) = write_users_fixtures();
        let captured: std::rc::Rc<std::cell::RefCell<Vec<u8>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let captured_for_answer = captured.clone();
        let runner = FakeRunner::new();
        runner.set_answer(move |command: &Command| {
            if command.name == "chpasswd" {
                if let Stdin::Pipe(bytes) = &command.stdin {
                    captured_for_answer.borrow_mut().extend_from_slice(bytes);
                }
            }
            Result::default()
        });
        let runner_handle = runner.clone();
        let (mut app, stdout, _) = test_app(runner, &[]);
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_stdin(Box::new(std::io::Cursor::new(
            b"correct horse battery staple\n".to_vec(),
        )));
        app.set_uid(0);
        assert_eq!(
            users_verb(&mut app, &users_args(&["set-password", "bob"])),
            EXIT_OK,
            "output = {}",
            stdout.text()
        );
        assert_eq!(
            String::from_utf8(captured.borrow().clone()).unwrap(),
            "bob:correct horse battery staple\n"
        );
        for command in runner_handle.commands() {
            assert!(
                !command.args.iter().any(|a| a.contains("correct horse")),
                "password leaked into argv: {:?}",
                argv(&command)
            );
        }
    }

    // The Hub writes the password line and may keep the pipe open; waiting
    // for end of input left the Hub on "Saving" forever. The write end stays
    // open here, so an EOF-waiting read would block until SIGALRM kills the
    // test binary (a loud failure, bounded at 10s).
    #[test]
    fn users_password_does_not_wait_for_end_of_input() {
        let (passwd_path, group_path) = write_users_fixtures();
        let mut fds = [0; 2];
        let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
        assert_eq!(rc, 0, "pipe failed");
        let (read_fd, write_fd) = (fds[0], fds[1]);
        let written =
            unsafe { libc::write(write_fd, b"hunter2\n".as_ptr() as *const libc::c_void, 8) };
        assert_eq!(written, 8);
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_uid(0);
        let input = unsafe { fs::File::from_raw_fd(read_fd) };
        app.set_stdin(Box::new(input));
        unsafe { libc::alarm(10) };
        let code = users_verb(&mut app, &users_args(&["set-password", "bob"]));
        unsafe {
            libc::alarm(0);
            libc::close(write_fd);
        }
        assert_eq!(code, EXIT_OK, "output = {}", stdout.text());
    }

    // An account added in the Hub logs into the administrator's shell (fish
    // on a default install), not a bare bash that skips the Redku terminal
    // setup.
    #[test]
    fn users_add_uses_the_administrators_shell() {
        let dir = temp_dir("users-add-shell");
        let fish = dir.join("fish");
        write_mode(&fish, b"#!/bin/sh\n", 0o755);
        fs::set_permissions(&fish, fs::Permissions::from_mode(0o755)).unwrap();
        for (admin_shell, want) in [
            (
                fish.to_string_lossy().into_owned(),
                fish.to_string_lossy().into_owned(),
            ),
            (
                dir.join("missing").to_string_lossy().into_owned(),
                "/bin/bash".to_string(),
            ),
            ("/usr/bin/nologin".to_string(), "/bin/bash".to_string()),
        ] {
            let passwd_path = dir.join("passwd");
            let group_path = dir.join("group");
            let passwd = format!(
                "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:{admin_shell}\n"
            );
            write_mode(&passwd_path, passwd.as_bytes(), 0o600);
            write_mode(&group_path, USERS_GROUP_FIXTURE.as_bytes(), 0o600);
            let runner = FakeRunner::new();
            let runner_handle = runner.clone();
            let (mut app, stdout, _) = test_app(runner, &[("PKEXEC_UID", "1000")]);
            app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
            app.set_group_path(group_path.to_string_lossy().into_owned());
            app.set_home_root(temp_dir("users-add-home").to_string_lossy().into_owned());
            app.set_stdin(Box::new(std::io::Cursor::new(b"secret\n".to_vec())));
            app.set_uid(0);
            assert_eq!(
                users_verb(
                    &mut app,
                    &users_args(&["add", "carol", "--full-name", "Carol", "--role", "standard",])
                ),
                EXIT_OK,
                "admin shell {admin_shell}: output = {}",
                stdout.text()
            );
            let mut shell = String::new();
            for command in runner_handle.commands() {
                if command.name == "useradd" {
                    for (i, arg) in command.args.iter().enumerate() {
                        if arg == "--shell" && i + 1 < command.args.len() {
                            shell = command.args[i + 1].clone();
                        }
                    }
                }
            }
            assert_eq!(shell, want, "admin shell {admin_shell}");
        }
    }

    // `delete --keep-files` archives the home under a dated name before
    // removing the account; the date comes from the injected clock.
    #[test]
    fn users_delete_keep_files_archives_home() {
        let dir = temp_dir("users-keep-files");
        let home_root = dir.join("home");
        fs::create_dir_all(home_root.join("bob")).unwrap();
        let passwd = format!(
            "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/bash\nbob:x:1001:1001:Bob:{}:/bin/zsh\n",
            home_root.join("bob").display()
        );
        let passwd_path = dir.join("passwd");
        let group_path = dir.join("group");
        write_mode(&passwd_path, passwd.as_bytes(), 0o600);
        write_mode(&group_path, USERS_GROUP_FIXTURE.as_bytes(), 0o600);

        let runner = FakeRunner::new();
        let runner_handle = runner.clone();
        let (mut app, stdout, _) = test_app(
            runner,
            &[("PKEXEC_UID", "1000"), ("REDKU_HOST_INIT", "systemd")],
        );
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_home_root(home_root.to_string_lossy().into_owned());
        app.set_today("2026-12-11".to_string());
        app.set_uid(0);
        assert_eq!(
            users_verb(&mut app, &users_args(&["delete", "bob", "--keep-files"])),
            EXIT_OK,
            "output = {}",
            stdout.text()
        );
        let home = home_root.join("bob");
        let archive = home_root.join(".removed").join("bob-2026-12-11");
        let argv_log: Vec<String> = runner_handle.commands().iter().map(argv).collect();
        assert!(
            argv_log.iter().any(|a| a
                == &format!(
                    "install -d -m 0700 {}",
                    home_root.join(".removed").display()
                )),
            "{argv_log:?}"
        );
        assert!(
            argv_log
                .iter()
                .any(|a| a == &format!("mv -- {} {}", home.display(), archive.display())),
            "{argv_log:?}"
        );
        assert!(argv_log.iter().any(|a| a == "userdel bob"), "{argv_log:?}");
    }

    // On a Btrfs home root the new account gets a subvolume populated from
    // the skeleton dir instead of a plain --create-home.
    #[test]
    fn users_add_with_subvolumes_populates_from_skeleton() {
        let (passwd_path, group_path) = write_users_fixtures();
        let home_root = temp_dir("users-add-subvol-home");
        let home_root_str = home_root.to_string_lossy().into_owned();
        let skeleton_dir = temp_dir("users-skel");
        let skeleton_str = skeleton_dir.to_string_lossy().into_owned();

        let runner = FakeRunner::new();
        runner.path("btrfs", true);
        let stat_argv = format!("stat -f -c %T {home_root_str}");
        let qgroup_argv = format!("btrfs qgroup show {home_root_str}");
        runner.set_answer(move |command: &Command| match argv(command).as_str() {
            a if a == stat_argv => Result {
                code: 0,
                output: "btrfs\n".to_string(),
                ..Result::default()
            },
            a if a == qgroup_argv => Result::default(),
            _ => Result::default(),
        });
        let runner_handle = runner.clone();
        let (mut app, stdout, _) = test_app(runner, &[("PKEXEC_UID", "1000")]);
        app.set_passwd_path(passwd_path.to_string_lossy().into_owned());
        app.set_group_path(group_path.to_string_lossy().into_owned());
        app.set_home_root(home_root_str.clone());
        app.set_skeleton_dir(skeleton_str.clone());
        app.set_stdin(Box::new(std::io::Cursor::new(b"secret\n".to_vec())));
        app.set_uid(0);
        assert_eq!(
            users_verb(
                &mut app,
                &users_args(&["add", "carol", "--full-name", "Carol", "--role", "standard",])
            ),
            EXIT_OK,
            "output = {}",
            stdout.text()
        );
        let home = home_root.join("carol");
        let argv_log: Vec<String> = runner_handle.commands().iter().map(argv).collect();
        assert!(
            argv_log.iter().any(|a| a.contains("--no-create-home")),
            "{argv_log:?}"
        );
        assert!(
            argv_log
                .iter()
                .any(|a| a == &format!("cp --archive -- {}/. {}", skeleton_str, home.display())),
            "{argv_log:?}"
        );
        assert!(
            argv_log
                .iter()
                .any(|a| a == &format!("chown --recursive carol:carol {}", home.display())),
            "{argv_log:?}"
        );
    }
}
