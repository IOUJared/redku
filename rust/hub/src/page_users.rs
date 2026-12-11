//! Users page (GPUI slice): people accounts, your login shell and prompt.
//!
//! Deviation (required note): in QML this is the Users tab of GlobalPage
//! (`GlobalPage.qml` tailTabs → `pages/users/UsersTab.qml`); as a GPUI
//! slice it becomes its own section/page here instead of a tab inside
//! General. The account half ports UsersTab + `users/*` (UserCard,
//! AddPersonDialog, PasswordDialog, StorageLimitDialog,
//! RemovePersonDialog); the shell/prompt half ports the terminal role
//! card in `KeybindsPage.qml` (`redku-hub shell get|set|prompt`,
//! `starship get|list|set|palette`), which QML keeps in Keybinds, not
//! Users — the brief asked for the shell picker on this page.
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
//! pkexec directly. The shell/starship verbs are hub verbs and go through
//! `backend::run`/`run_json`.
//!
//! `redku-host users list` carries no per-user shell field (name,
//! fullName, uid, role, permissions, home, loggedIn, storage), so the
//! shell shown here is the invoking account's, from `shell get`.
//! QML's Host.supports("users") gate has no GPUI equivalent; loads are
//! attempted and failures surface as text.
//!
//! Slice deviations: the QML popups become inline panels/forms on the
//! page (Add-person form, per-card password/limit/remove panels); the
//! avatar picker (file dialog, ~/.face, AccountsService busctl) is not
//! ported (no file picker in the slice); the shared TextField has no
//! secret masking, so passwords are visible while typed (they still
//! never reach argv).

use std::io::Write;
use std::process::{Command, Stdio};

use gpui::{
    div, prelude::*, px, rgba, Context, Div, ElementId, Entity, FontWeight, Render, ScrollHandle,
    Stateful, Window,
};
use serde_json::Value;

use crate::backend;
use crate::text_field::TextField;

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

#[derive(Debug, Clone, Default)]
struct ShellChoice {
    key: String,
    label: String,
    installed: bool,
}

/// Which inline panel (if any) is open, and for whom.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Panel {
    Password(String),
    Limit(String),
    Remove(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Password,
    Limit,
    Remove,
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

fn load_shell_choices() -> Result<(String, Vec<ShellChoice>, String), String> {
    let value = backend::run_json(&["shell", "get"])?;
    let choices = value
        .get("choices")
        .and_then(|v| v.as_array())
        .map(|rows| {
            rows.iter()
                .map(|row| ShellChoice {
                    key: str_of(row, "key"),
                    label: str_of(row, "label"),
                    installed: bool_of(row, "installed"),
                })
                .filter(|choice| !choice.key.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Ok((
        str_of(&value, "current"),
        choices,
        str_of(&value, "zshPrompt"),
    ))
}

const STARSHIP_ORDER: &[&str] = &["pill", "minimal", "two-line", "powerline", "lean"];

fn starship_name(id: &str) -> String {
    match id {
        "pill" => "Pill".to_string(),
        "minimal" => "Minimal".to_string(),
        "two-line" => "Two line".to_string(),
        "powerline" => "Powerline".to_string(),
        "lean" => "Lean".to_string(),
        other => other.to_string(),
    }
}

/// KeybindsPage.orderedStarshipLayouts: known five first, then the rest.
fn ordered_layouts(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = STARSHIP_ORDER
        .iter()
        .filter(|id| ids.iter().any(|known| known == **id))
        .map(|id| id.to_string())
        .collect();
    for id in ids {
        if !STARSHIP_ORDER.contains(&id.as_str()) {
            out.push(id.clone());
        }
    }
    out
}

fn load_starship() -> Result<(String, String, Vec<String>), String> {
    let state = backend::run_json(&["starship", "get"])?;
    let list = backend::run_json(&["starship", "list"])?;
    let ids: Vec<String> = list
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok((
        str_of(&state, "layout"),
        str_of(&state, "palette"),
        ordered_layouts(&ids),
    ))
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

fn toggle_control(
    id: String,
    on: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
    let track = div()
        .id(id)
        .w(px(52.))
        .h(px(28.))
        .rounded_full()
        .cursor_pointer()
        .flex()
        .items_center()
        .px_1()
        .bg(rgba(if on { ACCENT } else { TRACK }))
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .on_click(on_click);
    let track = if on {
        track.justify_end()
    } else {
        track.justify_start()
    };
    track
        .child(div().size(px(20.)).rounded_full().bg(rgba(0xffffffff)))
        .into_any()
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
    add_limit_on: bool,
    add_limit_field: Entity<TextField>,
    // login shell + prompt (KeybindsPage terminal card)
    shell_current: String,
    shell_choices: Vec<ShellChoice>,
    zsh_prompt: String,
    shell_error: String,
    starship_layout: String,
    starship_palette: String,
    starship_layouts: Vec<String>,
    starship_error: String,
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
        let (shell_current, shell_choices, zsh_prompt, shell_error) = match load_shell_choices() {
            Ok((current, choices, prompt)) => (current, choices, prompt, String::new()),
            Err(err) => (String::new(), Vec::new(), String::new(), err),
        };
        let (starship_layout, starship_palette, starship_layouts, starship_error) =
            match load_starship() {
                Ok((layout, palette, layouts)) => (layout, palette, layouts, String::new()),
                Err(err) => (String::new(), String::new(), Vec::new(), err),
            };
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
            pw_field: make_field(cx, "Password", ""),
            pw_confirm_field: make_field(cx, "Repeat password", ""),
            limit_field: make_field(cx, "For example, 128", ""),
            limit_custom: false,
            remove_confirm_field: make_field(cx, "type the user name to erase", ""),
            remove_erase: false,
            add_name: make_field(cx, "sam", ""),
            add_full_name: make_field(cx, "Sam Rivera", ""),
            add_role: "standard".to_string(),
            add_password: make_field(cx, "Password", ""),
            add_confirm: make_field(cx, "Repeat password", ""),
            add_perms,
            add_limit_on: false,
            add_limit_field: make_field(cx, "GiB · blank means no limit", ""),
            shell_current,
            shell_choices,
            zsh_prompt,
            shell_error,
            starship_layout,
            starship_palette,
            starship_layouts,
            starship_error,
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

    fn reload_shell(&mut self) {
        match load_shell_choices() {
            Ok((current, choices, prompt)) => {
                self.shell_current = current;
                self.shell_choices = choices;
                self.zsh_prompt = prompt;
                self.shell_error.clear();
            }
            Err(err) => self.shell_error = err,
        }
    }

    fn reload_starship(&mut self) {
        match load_starship() {
            Ok((layout, palette, layouts)) => {
                self.starship_layout = layout;
                self.starship_palette = palette;
                self.starship_layouts = layouts;
                self.starship_error.clear();
            }
            Err(err) => self.starship_error = err,
        }
    }

    // -- account mutations (pkexec redku-host users …) -------------------------

    /// One mutation round trip; refreshes the account list afterwards
    /// either way, like UsersTab.finishMutation. Returns success.
    fn mutate(
        &mut self,
        cx: &mut Context<Self>,
        args: Vec<String>,
        password: Option<&str>,
        ok_text: &str,
    ) -> bool {
        let (code, stdout, stderr) = run_pkexec_users(&args, password);
        let ok = code == 0;
        if ok {
            self.set_notice(ok_text, false);
        } else {
            self.set_notice(&mutation_error(code, &stdout, &stderr), true);
        }
        self.reload_users();
        cx.notify();
        ok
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
            self.set_notice("Enter a password.", true);
            cx.notify();
            return;
        }
        if password != confirm {
            self.set_notice("Passwords do not match.", true);
            cx.notify();
            return;
        }
        let ok = self.mutate(
            cx,
            vec!["set-password".to_string(), name.clone()],
            Some(&password),
            &format!("Password updated for {name}."),
        );
        if ok {
            self.panel = None;
            set_field_text(&self.pw_field, cx, "");
            set_field_text(&self.pw_confirm_field, cx, "");
            cx.notify();
        }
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
                    self.set_notice("Enter a storage limit greater than zero.", true);
                    cx.notify();
                    return;
                }
            }
        } else {
            0
        };
        let ok = self.mutate(
            cx,
            vec!["set-limit".to_string(), name.clone(), bytes.to_string()],
            None,
            &format!("Storage limit saved for {name}."),
        );
        if ok {
            self.panel = None;
            cx.notify();
        }
    }

    fn submit_remove(&mut self, cx: &mut Context<Self>) {
        let Some(Panel::Remove(name)) = self.panel.clone() else {
            return;
        };
        if self.remove_erase {
            let confirm = field_text(&self.remove_confirm_field, cx);
            if confirm.trim() != name {
                self.set_notice(&format!("Type {name} to erase this person's files."), true);
                cx.notify();
                return;
            }
        }
        let flag = if self.remove_erase {
            "--erase-files"
        } else {
            "--keep-files"
        };
        let ok = self.mutate(
            cx,
            vec!["delete".to_string(), name.clone(), flag.to_string()],
            None,
            &format!("Removed {name}."),
        );
        if ok {
            self.panel = None;
            cx.notify();
        }
    }

    fn submit_add(&mut self, cx: &mut Context<Self>) {
        let name = field_text(&self.add_name, cx);
        let name = name.trim().to_string();
        if name.is_empty() {
            self.set_notice("Enter a user name.", true);
            cx.notify();
            return;
        }
        let password = field_text(&self.add_password, cx);
        let confirm = field_text(&self.add_confirm, cx);
        if password.is_empty() {
            self.set_notice("Enter a password.", true);
            cx.notify();
            return;
        }
        if password != confirm {
            self.set_notice("Passwords do not match.", true);
            cx.notify();
            return;
        }
        let mut limit_bytes: u64 = 0;
        if self.add_limit_on {
            let text = field_text(&self.add_limit_field, cx);
            match gib_to_bytes(&text) {
                Some(bytes) => limit_bytes = bytes,
                None => {
                    self.set_notice("Enter a storage limit greater than zero.", true);
                    cx.notify();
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
        let ok_text = format!("Added {name}.");
        let ok = self.mutate(cx, args, Some(&password), &ok_text);
        if ok {
            set_field_text(&self.add_name, cx, "");
            set_field_text(&self.add_full_name, cx, "");
            set_field_text(&self.add_password, cx, "");
            set_field_text(&self.add_confirm, cx, "");
            set_field_text(&self.add_limit_field, cx, "");
            self.add_limit_on = false;
            self.add_role = "standard".to_string();
            self.add_perms = if self.permission_defs.iter().any(|def| def.id == "devices") {
                vec!["devices".to_string()]
            } else {
                Vec::new()
            };
            cx.notify();
        }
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
        }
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

    fn set_shell(&mut self, cx: &mut Context<Self>, key: String) {
        let Some(choice) = self
            .shell_choices
            .iter()
            .find(|choice| choice.key == key)
            .cloned()
        else {
            return;
        };
        if key == self.shell_current {
            return;
        }
        if !choice.installed {
            self.shell_error = format!("{} is not installed.", choice.label);
            cx.notify();
            return;
        }
        self.shell_error.clear();
        match backend::run(&["shell", "set", &key]) {
            Ok(_) => self.set_notice(&format!("Login shell set to {}.", choice.label), false),
            Err(err) => self.shell_error = err,
        }
        self.reload_shell();
        cx.notify();
    }

    fn set_zsh_prompt(&mut self, cx: &mut Context<Self>, mode: String) {
        if mode == self.zsh_prompt {
            return;
        }
        self.shell_error.clear();
        match backend::run(&["shell", "prompt", &mode]) {
            Ok(_) => {}
            Err(err) => self.shell_error = err,
        }
        self.reload_shell();
        cx.notify();
    }

    fn set_starship_layout(&mut self, cx: &mut Context<Self>, layout: String) {
        if layout == self.starship_layout {
            return;
        }
        self.starship_error.clear();
        match backend::run(&["starship", "set", &layout]) {
            Ok(_) => {}
            Err(err) => self.starship_error = err,
        }
        self.reload_starship();
        cx.notify();
    }

    fn set_starship_palette(&mut self, cx: &mut Context<Self>, mode: String) {
        if mode == self.starship_palette {
            return;
        }
        self.starship_error.clear();
        match backend::run(&["starship", "palette", &mode]) {
            Ok(_) => {}
            Err(err) => self.starship_error = err,
        }
        self.reload_starship();
        cx.notify();
    }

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

    fn panel_kind_for(&self, name: &str) -> Option<PanelKind> {
        match &self.panel {
            Some(Panel::Password(who)) if who == name => Some(PanelKind::Password),
            Some(Panel::Limit(who)) if who == name => Some(PanelKind::Limit),
            Some(Panel::Remove(who)) if who == name => Some(PanelKind::Remove),
            _ => None,
        }
    }

    fn user_panel(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let user = &self.users[index];
        let name = user.name.clone();
        let mut body = div().flex().flex_col().gap_2();
        match self.panel_kind_for(&name) {
            Some(PanelKind::Password) => {
                body =
                    body.child(field_row("NEW PASSWORD", &self.pw_field))
                        .child(field_row("CONFIRM", &self.pw_confirm_field))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    ghost_button(("user-pw-cancel", index as u64), "Cancel")
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.panel = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    solid_button(("user-pw-save", index as u64), "Save password")
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.submit_password(cx)
                                        })),
                                ),
                        );
            }
            Some(PanelKind::Limit) => {
                let current = if self.limit_custom { "custom" } else { "none" };
                body = body.child(self.segmented_plain(
                    cx,
                    "user-limit-mode",
                    &[("none", "No limit"), ("custom", "Custom")],
                    current,
                    UsersPage::set_limit_mode,
                ));
                if self.limit_custom {
                    body = body.child(field_row("LIMIT IN GiB", &self.limit_field));
                }
                body = body.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            ghost_button(("user-limit-cancel", index as u64), "Cancel").on_click(
                                cx.listener(|this, _event, _window, cx| {
                                    this.panel = None;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            solid_button(("user-limit-save", index as u64), "Save limit").on_click(
                                cx.listener(|this, _event, _window, cx| this.submit_limit(cx)),
                            ),
                        ),
                );
            }
            Some(PanelKind::Remove) => {
                let current = if self.remove_erase { "erase" } else { "keep" };
                body = body.child(self.segmented_plain(
                    cx,
                    "user-remove-choice",
                    &[("keep", "Keep files"), ("erase", "Erase files")],
                    current,
                    UsersPage::set_remove_choice,
                ));
                body = body.child(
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
                body = body.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            ghost_button(("user-remove-cancel", index as u64), "Cancel").on_click(
                                cx.listener(|this, _event, _window, cx| {
                                    this.panel = None;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            solid_button(("user-remove-save", index as u64), "Remove").on_click(
                                cx.listener(|this, _event, _window, cx| this.submit_remove(cx)),
                            ),
                        ),
                );
            }
            None => {}
        }
        body.into_any()
    }

    fn user_card(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let user = &self.users[index];
        let name = user.name.clone();
        let is_self = name == self.self_name;
        let last_admin = user.role == "admin" && self.admin_count() <= 1;
        let can_manage = self.can_manage();
        let initial = initial_for(&user.full_name, &user.name);

        let mut header =
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .size(px(40.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgba(PANEL))
                        .border_1()
                        .border_color(rgba(ACCENT))
                        .text_color(rgba(TEXT))
                        .child(initial),
                )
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
                                        .child("You")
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

        // Permissions (UserCard PERMISSIONS chips + Save).
        let mut perm_row = div().flex().flex_row().items_center().gap_2().child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child("PERMISSIONS"),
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
                    .child("No optional permissions are available on this system."),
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
                        .child("ROLE · Administrator (add another administrator first)"),
                );
            } else {
                card = card.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(div().text_size(px(12.)).text_color(rgba(DIM)).child("ROLE"))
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
            card = card.child(actions).child(self.user_panel(index, cx));
        }

        card.into_any()
    }

    fn add_form(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut form =
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_4()
                .rounded_md()
                .bg(rgba(PANEL))
                .border_1()
                .border_color(rgba(LINE))
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child("Add person"),
                )
                .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(
                    "They get a private home and their own desktop settings on first sign-in.",
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(div().flex_1().child(field_row("USER NAME", &self.add_name)))
                        .child(
                            div()
                                .flex_1()
                                .child(field_row("FULL NAME", &self.add_full_name)),
                        ),
                )
                .child(row_shell(
                    "Role",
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
                                .child(field_row("PASSWORD", &self.add_password)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(field_row("CONFIRM", &self.add_confirm)),
                        ),
                );

        if !self.permission_defs.is_empty() {
            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
            for (perm_index, def) in self.permission_defs.iter().enumerate() {
                let selected = self.add_perms.iter().any(|perm| perm == &def.id);
                let label = if def.label.is_empty() {
                    def.id.clone()
                } else {
                    def.label.clone()
                };
                let toggle_id = def.id.clone();
                chips = chips.child(
                    chip(("add-perm", perm_index as u64), &label, selected).on_click(cx.listener(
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
            form = form.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child("PERMISSIONS"),
                    )
                    .child(chips),
            );
        }

        if self.storage_caps.quota {
            form = form
                .child(row_shell(
                    "Storage limit",
                    "Optional. Blank off means no limit.",
                    toggle_control(
                        "add-limit-toggle".to_string(),
                        self.add_limit_on,
                        cx.listener(|this, _event, _window, cx| {
                            this.add_limit_on = !this.add_limit_on;
                            cx.notify();
                        }),
                    ),
                ))
                .child(field_row("LIMIT IN GiB", &self.add_limit_field));
        }

        form.child(
            div().flex().flex_row().gap_2().child(
                solid_button("add-person-submit", "Add person")
                    .on_click(cx.listener(|this, _event, _window, cx| this.submit_add(cx))),
            ),
        )
        .into_any()
    }

    fn shell_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        sections.push(section_header("LOGIN SHELL & PROMPT — THIS ACCOUNT"));
        if !self.shell_error.is_empty() {
            sections.push(
                div()
                    .text_size(px(13.))
                    .text_color(rgba(ERR))
                    .child(self.shell_error.clone())
                    .into_any(),
            );
        }

        let mut shell_chips = div().flex().flex_row().flex_wrap().gap_1();
        for (index, choice) in self.shell_choices.iter().enumerate() {
            let selected = choice.key == self.shell_current;
            let label = if choice.installed {
                choice.label.clone()
            } else {
                format!("{} (not installed)", choice.label)
            };
            let picked = choice.key.clone();
            shell_chips = shell_chips.child(
                chip(("login-shell-choice", index as u64), &label, selected).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        this.set_shell(cx, picked.clone());
                    },
                )),
            );
        }
        sections.push(row_shell(
            "Shell",
            "Account-wide; new terminals, TTYs and SSH sessions use this shell.",
            shell_chips.into_any(),
        ));

        sections.push(row_shell(
            "Zsh prompt",
            "Used when Zsh is selected.",
            self.segmented_plain(
                cx,
                "zsh-prompt",
                &[("starship", "Starship"), ("oh-my-zsh", "Oh My Zsh")],
                &self.zsh_prompt,
                UsersPage::set_zsh_prompt,
            ),
        ));

        let mut layout_chips = div().flex().flex_row().flex_wrap().gap_1();
        for (index, layout) in self.starship_layouts.iter().enumerate() {
            let picked = layout.clone();
            layout_chips = layout_chips.child(
                chip(
                    ("starship-layout", index as u64),
                    &starship_name(layout),
                    *layout == self.starship_layout,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.set_starship_layout(cx, picked.clone());
                })),
            );
        }
        sections.push(row_shell(
            "Starship layout",
            "Shared by Fish, Bash and Starship-powered Zsh.",
            layout_chips.into_any(),
        ));

        sections.push(row_shell(
            "Prompt palette",
            "",
            self.segmented_plain(
                cx,
                "starship-palette",
                &[("fixed", "Fixed"), ("wallpaper", "Follow wallpaper")],
                &self.starship_palette,
                UsersPage::set_starship_palette,
            ),
        ));

        if !self.starship_error.is_empty() {
            sections.push(
                div()
                    .text_size(px(13.))
                    .text_color(rgba(ERR))
                    .child(self.starship_error.clone())
                    .into_any(),
            );
        }
        sections.push(
            div()
                .text_size(px(12.))
                .text_color(rgba(FAINT))
                .child("Custom: ~/.config/fish/user.fish · ~/.config/bash/user.bash · ~/.config/zsh/user.zsh · ~/.config/zsh/oh-my-zsh/")
                .into_any(),
        );

        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(sections)
            .into_any()
    }
}

impl Render for UsersPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_manage = self.can_manage();
        let mut sections: Vec<gpui::AnyElement> = Vec::new();

        sections.push(section_header("PEOPLE"));
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_color(rgba(TEXT)).child(if can_manage {
                    "Accounts on this computer"
                } else {
                    "Ask an administrator"
                }))
                .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(if can_manage {
                    "Administrators can add people and manage roles, permissions, passwords and storage."
                } else {
                    "You can view accounts here. An administrator must make account changes."
                }))
                .into_any(),
        );

        if !self.load_error.is_empty() {
            sections.push(notice_line(&self.load_error.clone(), true));
        }
        if can_manage {
            sections.push(self.add_form(cx));
        }
        if self.users.is_empty() && self.load_error.is_empty() {
            sections.push(
                div()
                    .text_color(rgba(FAINT))
                    .child("No user accounts were found.")
                    .into_any(),
            );
        }
        for index in 0..self.users.len() {
            sections.push(self.user_card(index, cx));
        }
        sections.push(self.shell_section(cx));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child("Users"),
                    )
                    .child(
                        div()
                            .text_color(rgba(DIM))
                            .child("People on this computer, your login shell and prompt."),
                    ),
            )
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
            )
    }
}
