//! Users tab of the General page (QML `GlobalPage.qml` tailTabs →
//! `pages/users/UsersTab.qml`), embedded by GlobalPage. The account
//! half ports UsersTab + `users/*` (UserCard,
//! AddPersonDialog, PasswordDialog, StorageLimitDialog,
//! RemovePersonDialog). The login-shell/prompt pickers live on the
//! Keybinds Apps tab's terminal card, as in QML.
//!
//! Backend calls, exact argv as QML: account reads are unprivileged
//! `redku-host users list|caps`; mutations are
//! `pkexec redku-host users add <name> --full-name <n> --role <r>
//! [--perm <id>]... [--limit <bytes>]`, `set-role <name> <role>`,
//! `set-perms <name> <csv>`, `set-password <name>`, `set-limit <name>
//! <bytes>`, `delete <name> --keep-files|--erase-files`. Passwords travel
//! on stdin only (password + "\n", then stdin closes), never argv —
//! `backend::run_with_stdin` cannot be used because it runs the hub
//! binary, and `redku-host users` is not a hub verb, so this file spawns
//! pkexec directly.
//!
//! `redku-host users list` carries no per-user shell field (name,
//! fullName, uid, role, permissions, home, loggedIn, storage).
//! The Host.supports("users") gate reads `redku-host capabilities`;
//! unsupported systems get QML's honest unavailable card.
//!
//! The QML popups are modals here too (add/password/limit/remove over
//! a scrim, busy-disarmed while a mutation runs, Enter submits), and
//! the self avatar picks through the platform file prompt into
//! ~/.face + AccountsService exactly like UsersTab.setAvatar.
//! Passwords are masked fields and travel on stdin only, never argv.

use std::io::Write;
use std::process::{Command, Stdio};

use gpui::{
    div, img, prelude::*, px, rgba, Context, Div, ElementId, Entity, FontWeight, KeyDownEvent,
    ObjectFit, Render, ScrollHandle, Stateful, Subscription, Window,
};
use serde_json::Value;

use crate::backend;
use crate::text_field::{Submitted, TextField};
use redku_i18n::t;

// Palette matching main.rs.
const ACCENT: u32 = 0x7aa2f7ff;
const ON_ACCENT: u32 = 0x10131aff;
const PAGE_BG: u32 = 0x1a1d24ff;
const PANEL: u32 = 0x14161cff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const FAINT: u32 = 0x565f89ff;
const LINE: u32 = 0x2a2e3aff;
const TRACK: u32 = 0x2e3444ff;
const FIELD_BORDER: u32 = 0x3b4252ff;
const ERR: u32 = 0xe06c75ff;

// ---------------------------------------------------------------------------
// `redku-host users …` plumbing (UsersTab.qml Processes)
// ---------------------------------------------------------------------------

fn run_host(args: &[&str]) -> (i32, String, String) {
    match Command::new("redku-host").args(args).output() {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

/// `pkexec redku-host users <args>`; a password, when present, is written
/// to stdin followed by a newline and the pipe is closed, exactly like
/// UsersTab's actionProc (an open pipe would leave redku-host waiting).
fn run_pkexec_users(args: &[String], password: Option<&str>) -> (i32, String, String) {
    let mut command = Command::new("pkexec");
    command.arg("redku-host").arg("users").args(args);
    if password.is_some() {
        command.stdin(Stdio::piped());
    }
    let spawned = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(err) => return (1, String::new(), err.to_string()),
    };
    if let Some(secret) = password {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(secret.as_bytes());
            let _ = stdin.write_all(b"\n");
        }
    }
    match child.wait_with_output() {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

/// UsersTab.parseError: lift `{"error": …}` out of the output when present.
fn run_capture_vec(program: &str, args: &[String]) -> (i32, String, String) {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

fn parse_error(stdout: &str, stderr: &str, fallback: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(stdout.trim()) {
        if let Some(message) = value.get("error").and_then(|v| v.as_str()) {
            if !message.is_empty() {
                return message.to_string();
            }
        }
    }
    let plain = stdout.trim();
    if !plain.is_empty() {
        return plain.to_string();
    }
    let plain_err = stderr.trim();
    if !plain_err.is_empty() {
        return plain_err.to_string();
    }
    fallback.to_string()
}

/// UsersTab.finishMutation error text (pkexec 126 = auth dismissed).
fn mutation_error(code: i32, stdout: &str, stderr: &str) -> String {
    let fallback = if code == 126 {
        "Authentication was cancelled. Nothing was changed."
    } else {
        "The account change could not be completed."
    };
    parse_error(stdout, stderr, fallback)
}

fn str_of(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string()
}

fn bool_of(row: &Value, key: &str) -> bool {
    row.get(key)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn u64_of(row: &Value, key: &str) -> u64 {
    row.get(key).and_then(|value| value.as_u64()).unwrap_or(0)
}

/// UserCard.formatBytes.
fn format_bytes(value: u64) -> String {
    if value < 1024 {
        return format!("{value} B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut bytes = value as f64;
    let mut index = 0usize;
    while bytes >= 1024.0 && index < units.len() - 1 {
        bytes /= 1024.0;
        index += 1;
    }
    let text = if bytes >= 10.0 {
        format!("{bytes:.1}")
    } else {
        format!("{bytes:.2}")
    };
    format!(
        "{} {}",
        text.trim_end_matches('0').trim_end_matches('.'),
        units[index]
    )
}

fn fmt_gib(bytes: u64) -> String {
    let gib = bytes as f64 / 1_073_741_824.0;
    if gib.fract() == 0.0 {
        format!("{}", gib as u64)
    } else {
        let text = format!("{gib:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn gib_to_bytes(text: &str) -> Option<u64> {
    let gib: f64 = text.trim().parse().ok()?;
    if gib.is_finite() && gib > 0.0 {
        Some((gib * 1_073_741_824.0).round() as u64)
    } else {
        None
    }
}

fn initial_for(full_name: &str, name: &str) -> String {
    let value = if full_name.trim().is_empty() {
        name.trim()
    } else {
        full_name.trim()
    };
    value
        .chars()
        .next()
        .map(|ch| ch.to_uppercase().collect())
        .unwrap_or_else(|| "?".to_string())
}

// ---------------------------------------------------------------------------
// Loaded state shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct UserEntry {
    name: String,
    full_name: String,
    uid: i64,
    role: String,
    permissions: Vec<String>,
    selected_permissions: Vec<String>,
    home: String,
    logged_in: bool,
    storage_supported: bool,
    storage_reason: String,
    used_bytes: u64,
    limit_bytes: u64,
}

#[derive(Debug, Clone, Default)]
struct PermDef {
    id: String,
    label: String,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // subvolumes/reason mirror the caps payload; quota drives the UI
struct StorageCaps {
    subvolumes: bool,
    quota: bool,
    reason: String,
}

/// Which inline panel (if any) is open, and for whom.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Panel {
    Password(String),
    Limit(String),
    Remove(String),
    Add,
}

/// UsersTab.setAvatar's sh script, verbatim: thumbnail to ~/.face via
/// magick when present, JPEG re-encode over 1 MB, then AccountsService.
const AVATAR_SET_SCRIPT: &str = "src=$1; face=\"$HOME/.face\"; tmp=\"$face.new\"\nif command -v magick >/dev/null 2>&1; then\n  magick \"$src[0]\" -auto-orient -thumbnail 512x512^ -gravity center -extent 512x512 -strip \"PNG:$tmp\" || { echo \"Could not read that image.\"; exit 1; }\nelse cp -- \"$src\" \"$tmp\" || { echo \"Could not read that image.\"; exit 1; }; fi\n[ \"$(stat -c %s \"$tmp\")\" -gt 1000000 ] && magick \"$tmp\" -quality 90 \"JPEG:$tmp\"\nmv -f -- \"$tmp\" \"$face\" || exit 1\nbusctl --system call org.freedesktop.Accounts \"/org/freedesktop/Accounts/User$(id -u)\" org.freedesktop.Accounts.User SetIconFile s \"$face\" >/dev/null 2>&1 || true";

const AVATAR_REMOVE_SCRIPT: &str = "rm -f -- \"$HOME/.face\" \"$HOME/.face.icon\"\nbusctl --system call org.freedesktop.Accounts \"/org/freedesktop/Accounts/User$(id -u)\" org.freedesktop.Accounts.User SetIconFile s \"\" >/dev/null 2>&1 || true";

/// AvatarImage candidates, first hit wins: AccountsService icon, then
/// ~/.face / ~/.face.icon in the user's home.
fn avatar_candidate(user: &UserEntry) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if !user.name.is_empty() {
        candidates.push(std::path::PathBuf::from(format!(
            "/var/lib/AccountsService/icons/{}",
            user.name
        )));
    }
    if !user.home.is_empty() {
        candidates.push(std::path::PathBuf::from(&user.home).join(".face"));
        candidates.push(std::path::PathBuf::from(&user.home).join(".face.icon"));
    }
    candidates.into_iter().find(|path| path.exists())
}

/// Host.supports("users") + reason from `redku-host capabilities`.
fn load_users_gate() -> (bool, String) {
    let (code, out, _err) = run_host(&["capabilities"]);
    if code == 0 {
        if let Ok(value) = serde_json::from_str::<Value>(&out) {
            let supported = value
                .get("users")
                .and_then(|users| users.get("supported"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let reason = value
                .get("users")
                .and_then(|users| users.get("reason"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            return (
                supported,
                if !reason.is_empty() {
                    reason
                } else {
                    "User accounts are not available on this system.".to_string()
                },
            );
        }
    }
    (
        false,
        "User accounts are not available on this system.".to_string(),
    )
}

fn parse_users(stdout: &str) -> Result<(String, Vec<UserEntry>), String> {
    let value: Value = serde_json::from_str(stdout)
        .map_err(|err| format!("users list: unreadable reply ({err})"))?;
    if let Some(message) = value.get("error").and_then(|v| v.as_str()) {
        return Err(message.to_string());
    }
    let Some(rows) = value.get("users").and_then(|v| v.as_array()) else {
        return Ok((str_of(&value, "self"), Vec::new()));
    };
    let users = rows
        .iter()
        .map(|row| {
            let storage = row.get("storage").cloned().unwrap_or(Value::Null);
            let permissions: Vec<String> = row
                .get("permissions")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            UserEntry {
                name: str_of(row, "name"),
                full_name: str_of(row, "fullName"),
                uid: row.get("uid").and_then(|v| v.as_i64()).unwrap_or(0),
                role: {
                    let role = str_of(row, "role");
                    if role.is_empty() {
                        "standard".to_string()
                    } else {
                        role
                    }
                },
                selected_permissions: permissions.clone(),
                permissions,
                home: str_of(row, "home"),
                logged_in: bool_of(row, "loggedIn"),
                storage_supported: bool_of(&storage, "supported"),
                storage_reason: str_of(&storage, "reason"),
                used_bytes: u64_of(&storage, "usedBytes"),
                limit_bytes: u64_of(&storage, "limitBytes"),
            }
        })
        .filter(|user| !user.name.is_empty())
        .collect();
    Ok((str_of(&value, "self"), users))
}

fn load_users() -> Result<(String, Vec<UserEntry>), String> {
    let (code, stdout, stderr) = run_host(&["users", "list"]);
    if code != 0 {
        return Err(parse_error(
            &stdout,
            &stderr,
            "Could not load user accounts.",
        ));
    }
    parse_users(&stdout)
}

fn load_caps() -> Result<(Vec<PermDef>, StorageCaps), String> {
    let (code, stdout, stderr) = run_host(&["users", "caps"]);
    if code != 0 {
        return Err(parse_error(
            &stdout,
            &stderr,
            "Could not load account permissions.",
        ));
    }
    let value: Value = serde_json::from_str(&stdout)
        .map_err(|err| format!("users caps: unreadable reply ({err})"))?;
    if let Some(message) = value.get("error").and_then(|v| v.as_str()) {
        return Err(message.to_string());
    }
    // UsersTab drops the synthetic "admin" entry; role covers it.
    let defs: Vec<PermDef> = value
        .get("permissions")
        .and_then(|v| v.as_array())
        .map(|rows| {
            rows.iter()
                .map(|row| PermDef {
                    id: str_of(row, "id"),
                    label: str_of(row, "label"),
                })
                .filter(|def| !def.id.is_empty() && def.id != "admin")
                .collect()
        })
        .unwrap_or_default();
    let storage = value.get("storage").cloned().unwrap_or(Value::Null);
    let caps = StorageCaps {
        subvolumes: bool_of(&storage, "subvolumes"),
        quota: bool_of(&storage, "quota"),
        reason: str_of(&storage, "reason"),
    };
    Ok((defs, caps))
}

// ---------------------------------------------------------------------------
// TextField plumbing (as in page_lists)
// ---------------------------------------------------------------------------

fn make_field<V: 'static>(
    cx: &mut Context<V>,
    placeholder: &str,
    initial: &str,
) -> Entity<TextField> {
    let field = cx.new(|cx| TextField::new(cx, placeholder));
    if !initial.is_empty() {
        field.update(cx, |field, _cx| field.text = initial.to_string());
    }
    field
}

fn make_password_field<V: 'static>(cx: &mut Context<V>, placeholder: &str) -> Entity<TextField> {
    cx.new(|cx| TextField::new_password(cx, placeholder))
}

fn field_text<V: 'static>(field: &Entity<TextField>, cx: &mut Context<V>) -> String {
    field.read(cx).text.clone()
}

fn set_field_text<V: 'static>(field: &Entity<TextField>, cx: &mut Context<V>, text: &str) {
    field.update(cx, |field, _cx| field.text = text.to_string());
}

// ---------------------------------------------------------------------------
// Shared hand-rolled controls (palette = main.rs)
// ---------------------------------------------------------------------------

fn solid_button(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .font_weight(FontWeight::BOLD)
        .bg(rgba(ACCENT))
        .text_color(rgba(ON_ACCENT))
        .child(label.to_string())
}

fn ghost_button(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .text_color(rgba(DIM))
        .child(label.to_string())
}

fn chip(id: impl Into<ElementId>, label: &str, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .bg(rgba(if selected { ACCENT } else { PANEL }))
        .text_color(rgba(if selected { ON_ACCENT } else { DIM }))
        .child(label.to_string())
}

fn section_header(title: &str) -> gpui::AnyElement {
    div()
        .pt_2()
        .pb_1()
        .text_size(px(12.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgba(ACCENT))
        .child(title.to_string())
        .into_any()
}

fn notice_line(notice: &str, is_error: bool) -> gpui::AnyElement {
    if notice.is_empty() {
        return div().into_any();
    }
    div()
        .text_size(px(13.))
        .text_color(rgba(if is_error { ERR } else { DIM }))
        .child(notice.to_string())
        .into_any()
}

/// Label + description left, control right (a settings row).
fn row_shell(label: &str, desc: &str, control: gpui::AnyElement) -> gpui::AnyElement {
    let mut left = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_color(rgba(TEXT)).child(label.to_string()));
    if !desc.is_empty() {
        left = left.child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(desc.to_string()),
        );
    }
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_4()
        .px_4()
        .py_3()
        .rounded_md()
        .bg(rgba(PANEL))
        .border_1()
        .border_color(rgba(LINE))
        .child(left)
        .child(control)
        .into_any()
}

fn field_row(label: &str, field: &Entity<TextField>) -> gpui::AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(label.to_string()),
        )
        .child(div().child(field.clone()))
        .into_any()
}

// ---------------------------------------------------------------------------
// UsersPage
// ---------------------------------------------------------------------------

pub struct UsersPage {
    scroll: ScrollHandle,
    notice: String,
    notice_error: bool,
    load_error: String,
    // accounts
    users: Vec<UserEntry>,
    self_name: String,
    permission_defs: Vec<PermDef>,
    storage_caps: StorageCaps,
    panel: Option<Panel>,
    pw_field: Entity<TextField>,
    pw_confirm_field: Entity<TextField>,
    limit_field: Entity<TextField>,
    limit_custom: bool,
    remove_confirm_field: Entity<TextField>,
    remove_erase: bool,
    // add-person form
    add_name: Entity<TextField>,
    add_full_name: Entity<TextField>,
    add_role: String,
    add_password: Entity<TextField>,
    add_confirm: Entity<TextField>,
    add_perms: Vec<String>,
    add_limit_field: Entity<TextField>,
    // modal dialogs (QML popups): busy + error ride the open dialog
    dialog_busy: bool,
    dialog_error: String,
    users_supported: bool,
    unsupported_reason: String,
    avatar_revision: u64,
    avatar_busy: bool,
    _submit_subs: Vec<Subscription>,
}

impl UsersPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (self_name, users) = match load_users() {
            Ok((self_name, users)) => (self_name, users),
            Err(err) => {
                // Keep the load error visible; the page still renders.
                let page = UsersPage::blank(cx, String::new(), Vec::new());
                return UsersPage {
                    load_error: err,
                    ..page
                };
            }
        };
        UsersPage::blank(cx, self_name, users)
    }

    fn blank(cx: &mut Context<Self>, self_name: String, users: Vec<UserEntry>) -> Self {
        let (permission_defs, storage_caps, load_error) = match load_caps() {
            Ok((defs, caps)) => (defs, caps, String::new()),
            Err(err) => (Vec::new(), StorageCaps::default(), err),
        };
        let add_perms = if permission_defs.iter().any(|def| def.id == "devices") {
            vec!["devices".to_string()]
        } else {
            Vec::new()
        };
        let (users_supported, unsupported_reason) = load_users_gate();
        let pw_field = make_password_field(cx, t("Password"));
        let pw_confirm_field = make_password_field(cx, t("Repeat password"));
        let limit_field = make_field(cx, t("For example, 128"), "");
        let remove_confirm_field = make_field(cx, t("type the user name to erase"), "");
        let add_name = make_field(cx, t("sam"), "");
        let add_full_name = make_field(cx, t("Sam Rivera"), "");
        let add_password = make_password_field(cx, t("Password"));
        let add_confirm = make_password_field(cx, t("Repeat password"));
        let add_limit_field = make_field(cx, t("GiB \u{00b7} blank means no limit"), "");
        // Enter submits from the confirm/limit fields (QML onAccepted).
        let _submit_subs = vec![
            cx.subscribe(
                &pw_confirm_field,
                |this: &mut Self, _f, _ev: &Submitted, cx| {
                    this.submit_password(cx);
                },
            ),
            cx.subscribe(&limit_field, |this: &mut Self, _f, _ev: &Submitted, cx| {
                this.submit_limit(cx);
            }),
            cx.subscribe(
                &remove_confirm_field,
                |this: &mut Self, _f, _ev: &Submitted, cx| {
                    this.submit_remove(cx);
                },
            ),
            cx.subscribe(&add_confirm, |this: &mut Self, _f, _ev: &Submitted, cx| {
                this.submit_add(cx);
            }),
        ];
        UsersPage {
            scroll: ScrollHandle::new(),
            notice: String::new(),
            notice_error: false,
            load_error,
            users,
            self_name,
            permission_defs,
            storage_caps,
            panel: None,
            pw_field,
            pw_confirm_field,
            limit_field,
            limit_custom: false,
            remove_confirm_field,
            remove_erase: false,
            add_name,
            add_full_name,
            add_role: "standard".to_string(),
            add_password,
            add_confirm,
            add_perms,
            add_limit_field,
            dialog_busy: false,
            dialog_error: String::new(),
            users_supported,
            unsupported_reason,
            avatar_revision: 0,
            avatar_busy: false,
            _submit_subs,
        }
    }

    fn can_manage(&self) -> bool {
        self.users
            .iter()
            .any(|user| user.name == self.self_name && user.role == "admin")
    }

    fn admin_count(&self) -> usize {
        self.users
            .iter()
            .filter(|user| user.role == "admin")
            .count()
    }

    fn user_index(&self, name: &str) -> Option<usize> {
        self.users.iter().position(|user| user.name == name)
    }

    fn set_notice(&mut self, text: &str, error: bool) {
        self.notice = text.to_string();
        self.notice_error = error;
    }

    fn reload_users(&mut self) {
        match load_users() {
            Ok((self_name, users)) => {
                self.self_name = self_name;
                self.users = users;
                self.load_error.clear();
            }
            Err(err) => self.load_error = err,
        }
    }

    // -- account mutations (pkexec redku-host users …) -------------------------

    /// One mutation round trip; refreshes the account list afterwards
    /// either way, like UsersTab.finishMutation. Returns success.
    /// Async mutation round trip (QML actionProc): busy while pkexec
    /// runs; success closes dialogs, failure lands in the open dialog.
    fn mutate(
        &mut self,
        cx: &mut Context<Self>,
        args: Vec<String>,
        password: Option<&str>,
        ok_text: &str,
    ) {
        if self.dialog_busy {
            return;
        }
        self.dialog_busy = true;
        self.dialog_error.clear();
        let password = password.map(str::to_string);
        let ok_text = ok_text.to_string();
        backend::spawn_work(
            cx,
            move || run_pkexec_users(&args, password.as_deref()),
            move |this, cx, (code, stdout, stderr)| {
                this.dialog_busy = false;
                if code == 0 {
                    this.set_notice(&ok_text, false);
                    this.panel = None;
                } else {
                    let message = mutation_error(code, &stdout, &stderr);
                    this.dialog_error = message.clone();
                    this.set_notice(&message, true);
                }
                this.reload_users();
                cx.notify();
            },
        );
        cx.notify();
    }

    fn close_dialog(&mut self, cx: &mut Context<Self>) {
        if self.dialog_busy {
            return;
        }
        self.panel = None;
        self.dialog_error.clear();
        cx.notify();
    }

    fn dialog_fail(&mut self, cx: &mut Context<Self>, message: &str) {
        self.dialog_error = message.to_string();
        cx.notify();
    }

    fn set_role(&mut self, cx: &mut Context<Self>, name: String, role: String) {
        if !self.can_manage() {
            return;
        }
        let Some(index) = self.user_index(&name) else {
            return;
        };
        if self.users[index].role == role {
            return;
        }
        self.mutate(
            cx,
            vec!["set-role".to_string(), name.clone(), role],
            None,
            &format!("Role updated for {name}."),
        );
    }

    fn toggle_perm(&mut self, cx: &mut Context<Self>, name: String, id: String) {
        if !self.can_manage() {
            return;
        }
        let Some(index) = self.user_index(&name) else {
            return;
        };
        let selected = &mut self.users[index].selected_permissions;
        if let Some(pos) = selected.iter().position(|perm| perm == &id) {
            selected.remove(pos);
        } else {
            selected.push(id);
        }
        cx.notify();
    }

    /// UsersTab.setPermissions: drop any "admin" chip, re-add it first
    /// for administrators, then send the comma list.
    fn save_permissions(&mut self, cx: &mut Context<Self>, name: String) {
        if !self.can_manage() {
            return;
        }
        let Some(index) = self.user_index(&name) else {
            return;
        };
        if !self.permissions_dirty(index) {
            return;
        }
        let user = &self.users[index];
        let mut selected: Vec<String> = user
            .selected_permissions
            .iter()
            .filter(|perm| perm.as_str() != "admin")
            .cloned()
            .collect();
        if user.role == "admin" {
            selected.insert(0, "admin".to_string());
        }
        self.mutate(
            cx,
            vec!["set-perms".to_string(), name.clone(), selected.join(",")],
            None,
            &format!("Permissions saved for {name}."),
        );
    }

    fn permissions_dirty(&self, index: usize) -> bool {
        let user = &self.users[index];
        let mut a = user.selected_permissions.clone();
        let mut b: Vec<String> = user
            .permissions
            .iter()
            .filter(|perm| perm.as_str() != "admin")
            .cloned()
            .collect();
        if user.role == "admin" {
            a.retain(|perm| perm != "admin");
        }
        a.sort();
        b.sort();
        a != b
    }

    fn submit_password(&mut self, cx: &mut Context<Self>) {
        let Some(Panel::Password(name)) = self.panel.clone() else {
            return;
        };
        let password = field_text(&self.pw_field, cx);
        let confirm = field_text(&self.pw_confirm_field, cx);
        if password.is_empty() {
            self.dialog_fail(cx, "Enter a password.");
            return;
        }
        if password != confirm {
            self.dialog_fail(cx, "Passwords do not match.");
            return;
        }
        self.mutate(
            cx,
            vec!["set-password".to_string(), name.clone()],
            Some(&password),
            &format!("Password updated for {name}."),
        );
        set_field_text(&self.pw_field, cx, "");
        set_field_text(&self.pw_confirm_field, cx, "");
    }

    fn submit_limit(&mut self, cx: &mut Context<Self>) {
        let Some(Panel::Limit(name)) = self.panel.clone() else {
            return;
        };
        let bytes: u64 = if self.limit_custom {
            let text = field_text(&self.limit_field, cx);
            match gib_to_bytes(&text) {
                Some(bytes) => bytes,
                None => {
                    self.dialog_fail(cx, "Enter a storage limit greater than zero.");
                    return;
                }
            }
        } else {
            0
        };
        self.mutate(
            cx,
            vec!["set-limit".to_string(), name.clone(), bytes.to_string()],
            None,
            &format!("Storage limit saved for {name}."),
        );
    }

    fn submit_remove(&mut self, cx: &mut Context<Self>) {
        let Some(Panel::Remove(name)) = self.panel.clone() else {
            return;
        };
        if self.remove_erase {
            let confirm = field_text(&self.remove_confirm_field, cx);
            if confirm.trim() != name {
                self.dialog_fail(cx, &format!("Type {name} to erase this person's files."));
                return;
            }
        }
        let flag = if self.remove_erase {
            "--erase-files"
        } else {
            "--keep-files"
        };
        self.mutate(
            cx,
            vec!["delete".to_string(), name.clone(), flag.to_string()],
            None,
            &format!("Removed {name}."),
        );
    }

    fn submit_add(&mut self, cx: &mut Context<Self>) {
        let name = field_text(&self.add_name, cx);
        let name = name.trim().to_string();
        if name.is_empty() {
            self.dialog_fail(cx, "Enter a user name.");
            return;
        }
        let password = field_text(&self.add_password, cx);
        let confirm = field_text(&self.add_confirm, cx);
        if password.is_empty() {
            self.dialog_fail(cx, "Enter a password.");
            return;
        }
        if password != confirm {
            self.dialog_fail(cx, "Passwords do not match.");
            return;
        }
        let mut limit_bytes: u64 = 0;
        let limit_text = field_text(&self.add_limit_field, cx);
        if !limit_text.trim().is_empty() {
            match gib_to_bytes(&limit_text) {
                Some(bytes) => limit_bytes = bytes,
                None => {
                    self.dialog_fail(cx, "Enter a storage limit greater than zero.");
                    return;
                }
            }
        }
        let full_name = field_text(&self.add_full_name, cx);
        let mut args = vec![
            "add".to_string(),
            name.clone(),
            "--full-name".to_string(),
            full_name.trim().to_string(),
            "--role".to_string(),
            self.add_role.clone(),
        ];
        for perm in &self.add_perms {
            args.push("--perm".to_string());
            args.push(perm.clone());
        }
        if limit_bytes > 0 {
            args.push("--limit".to_string());
            args.push(limit_bytes.to_string());
        }
        // QML clears the secret fields at submit time; the rest of the
        // form resets on open (openForCreate).
        set_field_text(&self.add_password, cx, "");
        set_field_text(&self.add_confirm, cx, "");
        let ok_text = format!("Added {name}.");
        self.mutate(cx, args, Some(&password), &ok_text);
    }

    /// UsersTab.setAvatar / removeAvatar (async sh round trip).
    fn run_avatar_script(&mut self, cx: &mut Context<Self>, args: Vec<String>) {
        if self.avatar_busy {
            return;
        }
        self.avatar_busy = true;
        cx.notify();
        backend::spawn_work(
            cx,
            move || run_capture_vec("sh", &args),
            |this, cx, (code, out, _err)| {
                this.avatar_busy = false;
                if code == 0 {
                    this.avatar_revision += 1;
                } else {
                    this.set_notice(
                        &parse_error(&out, "", "The profile picture could not be changed."),
                        true,
                    );
                }
                cx.notify();
            },
        );
    }

    fn set_avatar(&mut self, cx: &mut Context<Self>, path: &std::path::Path) {
        self.run_avatar_script(
            cx,
            vec![
                "-c".to_string(),
                AVATAR_SET_SCRIPT.to_string(),
                "sh".to_string(),
                path.to_string_lossy().into_owned(),
            ],
        );
    }

    fn remove_avatar(&mut self, cx: &mut Context<Self>) {
        self.run_avatar_script(cx, vec!["-c".to_string(), AVATAR_REMOVE_SCRIPT.to_string()]);
    }

    fn open_panel(&mut self, cx: &mut Context<Self>, panel: Panel) {
        match &panel {
            Panel::Password(_) => {
                set_field_text(&self.pw_field, cx, "");
                set_field_text(&self.pw_confirm_field, cx, "");
            }
            Panel::Limit(name) => {
                let current = self
                    .user_index(name)
                    .map(|index| self.users[index].limit_bytes)
                    .unwrap_or(0);
                self.limit_custom = current > 0;
                set_field_text(
                    &self.limit_field,
                    cx,
                    &if current > 0 {
                        fmt_gib(current)
                    } else {
                        String::new()
                    },
                );
            }
            Panel::Remove(_) => {
                self.remove_erase = false;
                set_field_text(&self.remove_confirm_field, cx, "");
            }
            Panel::Add => {
                // AddPersonDialog.reset()
                set_field_text(&self.add_name, cx, "");
                set_field_text(&self.add_full_name, cx, "");
                set_field_text(&self.add_password, cx, "");
                set_field_text(&self.add_confirm, cx, "");
                set_field_text(&self.add_limit_field, cx, "");
                self.add_role = "standard".to_string();
                self.add_perms = if self.permission_defs.iter().any(|def| def.id == "devices") {
                    vec!["devices".to_string()]
                } else {
                    Vec::new()
                };
            }
        }
        self.dialog_error.clear();
        self.panel = Some(panel);
        cx.notify();
    }

    fn set_add_role(&mut self, cx: &mut Context<Self>, role: String) {
        self.add_role = role;
        cx.notify();
    }

    fn set_limit_mode(&mut self, cx: &mut Context<Self>, mode: String) {
        self.limit_custom = mode == "custom";
        cx.notify();
    }

    fn set_remove_choice(&mut self, cx: &mut Context<Self>, choice: String) {
        self.remove_erase = choice == "erase";
        cx.notify();
    }

    // -- shell / prompt actions (hub verbs, KeybindsPage terminal card) --------

    // -- rendering --------------------------------------------------------------

    fn segmented_plain(
        &self,
        cx: &mut Context<Self>,
        prefix: &'static str,
        options: &[(&'static str, &'static str)],
        current: &str,
        apply: fn(&mut Self, &mut Context<Self>, String),
    ) -> gpui::AnyElement {
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(rgba(PAGE_BG))
            .border_1()
            .border_color(rgba(LINE));
        for (index, (value, label)) in options.iter().enumerate() {
            let picked = value.to_string();
            row = row.child(
                chip((prefix, index as u64), label, *value == current).on_click(
                    cx.listener(move |this, _event, _window, cx| apply(this, cx, picked.clone())),
                ),
            );
        }
        row.into_any()
    }

    fn segmented_for_user(
        &self,
        cx: &mut Context<Self>,
        prefix: String,
        name: &str,
        options: &[(&'static str, &'static str)],
        current: &str,
        apply: fn(&mut Self, &mut Context<Self>, String, String),
    ) -> gpui::AnyElement {
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(rgba(PAGE_BG))
            .border_1()
            .border_color(rgba(LINE));
        for (index, (value, label)) in options.iter().enumerate() {
            let picked = value.to_string();
            let who = name.to_string();
            row = row.child(
                chip(format!("{prefix}-{index}"), label, *value == current).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        apply(this, cx, who.clone(), picked.clone());
                    },
                )),
            );
        }
        row.into_any()
    }

    fn user_card(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let user = &self.users[index];
        let name = user.name.clone();
        let is_self = name == self.self_name;
        let last_admin = user.role == "admin" && self.admin_count() <= 1;
        let can_manage = self.can_manage();
        let initial = initial_for(&user.full_name, &user.name);

        let avatar_path = avatar_candidate(user);
        let has_avatar = avatar_path.is_some();
        let avatar_view: gpui::AnyElement = match &avatar_path {
            Some(path) => div()
                .size(px(40.))
                .rounded_full()
                .overflow_hidden()
                .border_1()
                .border_color(rgba(ACCENT))
                .child(
                    img(path.clone())
                        .id(format!("user-avatar-{index}-{}", self.avatar_revision))
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Cover),
                )
                .into_any(),
            None => div()
                .size(px(40.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(PANEL))
                .border_1()
                .border_color(rgba(ACCENT))
                .text_color(rgba(TEXT))
                .child(initial.clone())
                .into_any(),
        };
        let mut header =
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(avatar_view)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_color(rgba(TEXT))
                                .child(if user.full_name.is_empty() {
                                    user.name.clone()
                                } else {
                                    user.full_name.clone()
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgba(FIELD_BORDER))
                                        .text_size(px(11.))
                                        .text_color(rgba(DIM))
                                        .child(if user.role == "admin" {
                                            "Administrator"
                                        } else {
                                            "Standard"
                                        }),
                                )
                                .child(if is_self {
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .bg(rgba(ACCENT))
                                        .text_color(rgba(ON_ACCENT))
                                        .text_size(px(11.))
                                        .child(t("You"))
                                        .into_any()
                                } else {
                                    div().into_any()
                                })
                                .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(
                                    format!(
                                        "{} · UID {} · {}",
                                        if user.logged_in {
                                            "Signed in"
                                        } else {
                                            "Signed out"
                                        },
                                        user.uid,
                                        user.home
                                    ),
                                )),
                        ),
                );

        // Storage line + bar (UserCard HOME STORAGE).
        let storage_text = if !user.storage_supported {
            if user.storage_reason.is_empty() {
                "Storage information is unavailable.".to_string()
            } else {
                user.storage_reason.clone()
            }
        } else if user.limit_bytes > 0 {
            format!(
                "{} / {}",
                format_bytes(user.used_bytes),
                format_bytes(user.limit_bytes)
            )
        } else {
            format!("{} · No limit", format_bytes(user.used_bytes))
        };
        let fraction = if user.limit_bytes > 0 {
            (user.used_bytes as f64 / user.limit_bytes as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let fill = (200.0 * fraction as f32).max(0.0);
        header = header.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(storage_text),
                )
                .child(
                    div()
                        .w(px(200.))
                        .h(px(5.))
                        .rounded_full()
                        .bg(rgba(TRACK))
                        .child(
                            div()
                                .w(px(fill))
                                .h_full()
                                .rounded_full()
                                .bg(rgba(if fraction > 0.9 { ERR } else { ACCENT })),
                        ),
                ),
        );

        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_md()
            .bg(rgba(PANEL))
            .border_1()
            .border_color(rgba(LINE))
            .child(header);

        // Profile picture row (self only, UserCard.qml).
        if is_self {
            let mut photo_buttons = div().flex().flex_row().gap_2().child(
                ghost_button(
                    format!("user-avatar-choose-{index}"),
                    if has_avatar { "CHANGE" } else { "CHOOSE" },
                )
                .opacity(if self.avatar_busy { 0.5 } else { 1.0 })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if this.avatar_busy {
                        return;
                    }
                    crate::live::prompt_for_files(
                        cx,
                        gpui::PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Choose a profile picture".into()),
                        },
                        |this, cx, paths| {
                            if let Some(path) = paths.and_then(|mut paths| paths.drain(..).next()) {
                                this.set_avatar(cx, &path);
                            }
                        },
                    );
                })),
            );
            if has_avatar {
                photo_buttons = photo_buttons.child(
                    ghost_button(format!("user-avatar-remove-{index}"), "REMOVE")
                        .opacity(if self.avatar_busy { 0.5 } else { 1.0 })
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.remove_avatar(cx);
                        })),
                );
            }
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("PROFILE PICTURE")),
                    )
                    .child(photo_buttons),
            );
        }

        // Permissions (UserCard PERMISSIONS chips + Save).
        let mut perm_row = div().flex().flex_row().items_center().gap_2().child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(t("PERMISSIONS")),
        );
        if can_manage {
            let save_name = name.clone();
            perm_row = perm_row.child(
                ghost_button(("user-perm-save", index as u64), "Save").on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        if this
                            .user_index(&save_name)
                            .map(|i| this.permissions_dirty(i))
                            .unwrap_or(false)
                        {
                            this.save_permissions(cx, save_name.clone());
                        }
                    },
                )),
            );
        }
        card = card.child(perm_row);
        if self.permission_defs.is_empty() {
            card = card.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(FAINT))
                    .child(t("No optional permissions are available on this system.")),
            );
        } else {
            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
            for (perm_index, def) in self.permission_defs.iter().enumerate() {
                let selected = user.selected_permissions.iter().any(|perm| perm == &def.id);
                let label = if def.label.is_empty() {
                    def.id.clone()
                } else {
                    def.label.clone()
                };
                let toggle_name = name.clone();
                let toggle_id = def.id.clone();
                let chip_view = chip(format!("user-perm-{index}-{perm_index}"), &label, selected);
                chips = if can_manage {
                    chips.child(chip_view.on_click(cx.listener(
                        move |this, _event, _window, cx| {
                            this.toggle_perm(cx, toggle_name.clone(), toggle_id.clone());
                        },
                    )))
                } else {
                    chips.child(chip_view)
                };
            }
            card = card.child(chips);
        }

        if can_manage {
            // Role segmented (UserCard ROLE), disabled for the last admin.
            if last_admin {
                card = card.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("ROLE · Administrator (add another administrator first)")),
                );
            } else {
                card = card.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgba(DIM))
                                .child(t("ROLE")),
                        )
                        .child(self.segmented_for_user(
                            cx,
                            format!("user-role-{index}"),
                            &name,
                            &[("admin", "Administrator"), ("standard", "Standard")],
                            &user.role,
                            UsersPage::set_role,
                        )),
                );
            }

            let mut actions = div().flex().flex_row().flex_wrap().gap_2();
            let pw_name = name.clone();
            actions = actions.child(
                ghost_button(("user-pw-open", index as u64), "Reset password").on_click(
                    cx.listener(move |this, _event, _window, cx| {
                        this.open_panel(cx, Panel::Password(pw_name.clone()));
                    }),
                ),
            );
            if self.storage_caps.quota {
                let limit_name = name.clone();
                actions = actions.child(
                    ghost_button(("user-limit-open", index as u64), "Set limit").on_click(
                        cx.listener(move |this, _event, _window, cx| {
                            this.open_panel(cx, Panel::Limit(limit_name.clone()));
                        }),
                    ),
                );
            }
            let remove_name = name.clone();
            let remove_armed = !is_self && !last_admin;
            actions =
                if remove_armed {
                    actions.child(
                        ghost_button(("user-remove-open", index as u64), "Remove").on_click(
                            cx.listener(move |this, _event, _window, cx| {
                                this.open_panel(cx, Panel::Remove(remove_name.clone()));
                            }),
                        ),
                    )
                } else {
                    actions.child(div().text_size(px(12.)).text_color(rgba(FAINT)).child(
                        if is_self {
                            "You can't remove yourself."
                        } else {
                            "Add another administrator first."
                        },
                    ))
                };
            card = card.child(actions);
        }

        card.into_any()
    }

    fn dialog_buttons(
        &self,
        cx: &mut Context<Self>,
        submit_label: &str,
        busy_label: &str,
        submit: fn(&mut Self, &mut Context<Self>),
    ) -> gpui::AnyElement {
        div()
            .flex()
            .flex_row()
            .gap_2()
            .justify_end()
            .child(
                ghost_button("user-dialog-cancel", t("CANCEL"))
                    .opacity(if self.dialog_busy { 0.5 } else { 1.0 })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.close_dialog(cx);
                    })),
            )
            .child(
                solid_button(
                    "user-dialog-submit",
                    if self.dialog_busy {
                        busy_label
                    } else {
                        submit_label
                    },
                )
                .opacity(if self.dialog_busy { 0.6 } else { 1.0 })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if !this.dialog_busy {
                        submit(this, cx);
                    }
                })),
            )
            .into_any()
    }

    fn dialog_error_line(&self) -> gpui::AnyElement {
        if self.dialog_error.is_empty() {
            div().into_any()
        } else {
            div()
                .text_size(px(12.))
                .text_color(rgba(ERR))
                .child(self.dialog_error.clone())
                .into_any()
        }
    }

    /// The modal shell (QML Popup): dim scrim, centred card, outside
    /// click dismisses only when nothing is running.
    fn dialog_shell(
        &self,
        cx: &mut Context<Self>,
        width: f32,
        content: gpui::AnyElement,
    ) -> gpui::AnyElement {
        div()
            .absolute()
            .inset_0()
            .bg(rgba(0x000000a6))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, cx| this.close_dialog(cx)),
            )
            .child(
                div()
                    .id("user-dialog")
                    .w(px(width))
                    .max_h(px(640.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_5()
                    .rounded_md()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(FIELD_BORDER))
                    .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child(content),
            )
            .into_any()
    }

    fn dialog_head(
        &self,
        eyebrow: &str,
        eyebrow_err: bool,
        title: &str,
        desc: &str,
    ) -> gpui::AnyElement {
        let mut head = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(if eyebrow_err { ERR } else { FAINT }))
                    .child(eyebrow.to_string()),
            )
            .child(
                div()
                    .text_size(px(16.))
                    .text_color(rgba(TEXT))
                    .child(title.to_string()),
            );
        if !desc.is_empty() {
            head = head.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(desc.to_string()),
            );
        }
        head.into_any()
    }

    fn render_dialog(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        match &self.panel {
            Some(Panel::Password(name)) => {
                let content = div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.dialog_head(
                        "RESET PASSWORD",
                        false,
                        &format!("New password for {name}"),
                        "",
                    ))
                    .child(field_row(t("NEW PASSWORD"), &self.pw_field))
                    .child(field_row(t("CONFIRM"), &self.pw_confirm_field))
                    .child(self.dialog_error_line())
                    .child(self.dialog_buttons(
                        cx,
                        "SAVE PASSWORD",
                        "SAVING\u{2026}",
                        UsersPage::submit_password,
                    ))
                    .into_any();
                self.dialog_shell(cx, 440.0, content)
            }
            Some(Panel::Limit(name)) => {
                let current = if self.limit_custom { "custom" } else { "none" };
                let mut body = div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.dialog_head(
                        "HOME STORAGE",
                        false,
                        &format!("Storage limit for {name}"),
                        "A limit is enforced only when this home supports filesystem quotas.",
                    ))
                    .child(self.segmented_plain(
                        cx,
                        "user-limit-mode",
                        &[("none", "No limit"), ("custom", "Custom")],
                        current,
                        UsersPage::set_limit_mode,
                    ));
                if self.limit_custom {
                    body = body.child(field_row(t("LIMIT IN GiB"), &self.limit_field));
                }
                let content = body
                    .child(self.dialog_error_line())
                    .child(self.dialog_buttons(
                        cx,
                        "SAVE LIMIT",
                        "SAVING\u{2026}",
                        UsersPage::submit_limit,
                    ))
                    .into_any();
                self.dialog_shell(cx, 440.0, content)
            }
            Some(Panel::Remove(name)) => {
                let current = if self.remove_erase { "erase" } else { "keep" };
                let mut body = div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.dialog_head(
                        "REMOVE PERSON",
                        true,
                        &format!("Remove {name}?"),
                        "Signed-in people cannot be removed. The last administrator and your own account are protected.",
                    ))
                    .child(self.segmented_plain(
                        cx,
                        "user-remove-choice",
                        &[("keep", "Keep files"), ("erase", "Erase files")],
                        current,
                        UsersPage::set_remove_choice,
                    ))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(if self.remove_erase { ERR } else { DIM }))
                            .child(if self.remove_erase {
                                "The home subvolume or folder is deleted. Snapshots may still retain old data."
                            } else {
                                "The home folder is moved to the removed-accounts archive."
                            }),
                    );
                if self.remove_erase {
                    body = body.child(field_row(
                        &format!("TYPE {name} TO ERASE"),
                        &self.remove_confirm_field,
                    ));
                }
                let content = body
                    .child(self.dialog_error_line())
                    .child(self.dialog_buttons(
                        cx,
                        "REMOVE",
                        "REMOVING\u{2026}",
                        UsersPage::submit_remove,
                    ))
                    .into_any();
                self.dialog_shell(cx, 480.0, content)
            }
            Some(Panel::Add) => {
                let mut body = div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.dialog_head(
                        "ADD PERSON",
                        false,
                        "A separate Redku account",
                        "They get a private home and their own desktop settings on first sign-in.",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(field_row(t("USER NAME"), &self.add_name)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(field_row(t("FULL NAME"), &self.add_full_name)),
                            ),
                    )
                    .child(row_shell(
                        "ROLE",
                        "",
                        self.segmented_plain(
                            cx,
                            "add-role",
                            &[("admin", "Administrator"), ("standard", "Standard")],
                            &self.add_role,
                            UsersPage::set_add_role,
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(field_row(t("PASSWORD"), &self.add_password)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(field_row(t("CONFIRM"), &self.add_confirm)),
                            ),
                    );
                if !self.permission_defs.is_empty() {
                    let mut chips = div().flex().flex_row().flex_wrap().gap_1();
                    for (perm_index, def) in self.permission_defs.iter().enumerate() {
                        if def.id == "admin" {
                            continue;
                        }
                        let selected = self.add_perms.iter().any(|perm| perm == &def.id);
                        let label = if def.label.is_empty() {
                            def.id.clone()
                        } else {
                            def.label.clone()
                        };
                        let toggle_id = def.id.clone();
                        chips = chips.child(
                            chip(
                                ("add-perm", perm_index as u64),
                                &format!("{} {}", if selected { "\u{2713}" } else { "+" }, label),
                                selected,
                            )
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    if let Some(pos) =
                                        this.add_perms.iter().position(|perm| perm == &toggle_id)
                                    {
                                        this.add_perms.remove(pos);
                                    } else {
                                        this.add_perms.push(toggle_id.clone());
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgba(DIM))
                                    .child(t("PERMISSIONS")),
                            )
                            .child(chips),
                    );
                }
                if self.storage_caps.quota {
                    body = body.child(field_row(
                        "STORAGE LIMIT \u{00b7} OPTIONAL",
                        &self.add_limit_field,
                    ));
                }
                let content = body
                    .child(self.dialog_error_line())
                    .child(self.dialog_buttons(
                        cx,
                        "ADD PERSON",
                        "ADDING\u{2026}",
                        UsersPage::submit_add,
                    ))
                    .into_any();
                self.dialog_shell(cx, 540.0, content)
            }
            None => div().into_any(),
        }
    }
}

impl Render for UsersPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_manage = self.can_manage();
        let mut sections: Vec<gpui::AnyElement> = Vec::new();

        if !self.users_supported {
            sections.push(section_header(t("USERS")));
            sections.push(
                div()
                    .text_color(rgba(DIM))
                    .child(self.unsupported_reason.clone())
                    .into_any(),
            );
        } else {
            sections.push(section_header(t("PEOPLE")));
            sections.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_color(rgba(TEXT)).child(if can_manage {
                                "Accounts on this computer"
                            } else {
                                "Ask an administrator"
                            }))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgba(DIM))
                                    .child(if can_manage {
                                        "Administrators can add people and manage roles, permissions, passwords and storage."
                                    } else {
                                        "You can view accounts here. An administrator must make account changes."
                                    }),
                            ),
                    )
                    .child(if can_manage {
                        solid_button("user-add-open", t("ADD PERSON"))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.open_panel(cx, Panel::Add);
                            }))
                            .into_any()
                    } else {
                        div().into_any()
                    })
                    .into_any(),
            );

            if !self.load_error.is_empty() {
                sections.push(notice_line(&self.load_error.clone(), true));
            }
            if self.users.is_empty() && self.load_error.is_empty() {
                sections.push(
                    div()
                        .text_color(rgba(FAINT))
                        .child(t("No user accounts were found."))
                        .into_any(),
                );
            }
            for index in 0..self.users.len() {
                sections.push(self.user_card(index, cx));
            }
        }

        let mut root = div()
            .id("users-root")
            .relative()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if this.panel.is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_dialog(cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(notice_line(&self.notice.clone(), self.notice_error))
            .child(
                div()
                    .id("users-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(sections),
            );
        if self.panel.is_some() {
            root = root.child(self.render_dialog(cx));
        }
        root
    }
}
