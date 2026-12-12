//! List-editor pages for the GPUI Hub: Session, Window Rules, App
//! Overrides, Layer Rules. Each page edits one array-valued key of the
//! desktop store (`desktop.autostart`/`desktop.env`,
//! `desktop.windowRules`, `desktop.appOverrides`,
//! `wm.hyprland.layerRules`), mirroring the QML pages of the same names.
//!
//! Persistence model (GPUI slice — deliberately simpler than the QML
//! draft/committed ledger in Hub.qml): each page loads the whole
//! effective store on open via `redku-hub desktop get`, keeps its records
//! locally, and Save writes the whole store back via
//! `redku-hub desktop save <json>` with only its own list replaced —
//! every other store key round-trips untouched. Revert reloads from the
//! backend. Consequence: two of these pages open at once could clobber
//! each other's unsaved edits on Save; the Hub shows one section at a
//! time, so this is the accepted slice trade-off.
//!
//! Text edits commit on interaction, not per keystroke: every button
//! handler first syncs the row TextFields back into the record maps
//! (Save, Add, Remove, Clear, action/segment changes), the GPUI
//! equivalent of the QML pages' commit-on-editing-finished discipline.
//! The shared TextField entity cannot be given a cursor position
//! programmatically, so a freshly loaded field shows its insertion
//! cursor at offset 0 until the user moves it.
//!
//! The WindowRules action catalogue and the AppOverrides open-window
//! picker use the shared Picker overlay (330px card, filter, count,
//! Enter-first/Esc-dismiss); the Session cards sit side by side with
//! `modelsKey` gating. Remaining slice deviations: LayerRules always
//! uses the bespoke Hyprland editor (the provider-schema stand-down is
//! not ported), and i18n is not yet applied to these pages.

use gpui::{
    div, prelude::*, px, rgba, Bounds, Context, Div, ElementId, Entity, FontWeight, KeyDownEvent,
    Pixels, Render, ScrollHandle, Stateful, Subscription, Window,
};
use serde_json::{json, Map, Value};

use crate::backend;
use crate::page_window::{
    caps_from_frame, grouped_provider_sections, load_advanced, load_gate_snapshot, load_host_caps,
    pull_provider_fields, seg_options, sync_provider_fields, Gate, PageStore,
};
use crate::text_field::{Submitted, TextField};
use redku_i18n::t;

// Palette matching main.rs sidebar/page styling.
const ACCENT: u32 = 0x7aa2f7ff;
const ON_ACCENT: u32 = 0x10131aff;
const PAGE_BG: u32 = 0x1a1d24ff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const FAINT: u32 = 0x565f89ff;
const LINE: u32 = 0x2a2e3aff;
const FIELD_BORDER: u32 = 0x3b4252ff;
const CHIP_BG: u32 = 0x14161cff;
const ERR: u32 = 0xe06c75ff;

// ---------------------------------------------------------------------------
// Store helpers: dotted-path get/set over the nested effective store,
// the Hub.qml pathGet/pathSet pair.
// ---------------------------------------------------------------------------

fn path_get<'a>(store: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = store;
    for part in path.split('.') {
        cur = cur.as_object()?.get(part)?;
    }
    Some(cur)
}

fn path_set(store: &mut Value, path: &str, value: Value) {
    if !store.is_object() {
        *store = json!({});
    }
    let parts: Vec<&str> = path.split('.').collect();
    let mut cur = store;
    for part in &parts[..parts.len() - 1] {
        let obj = cur.as_object_mut().expect("path_set walks objects");
        let next = obj.entry(part.to_string()).or_insert_with(|| json!({}));
        if !next.is_object() {
            *next = json!({});
        }
        cur = next;
    }
    cur.as_object_mut()
        .expect("path_set walks objects")
        .insert(parts[parts.len() - 1].to_string(), value);
}

/// Loads the whole effective store from the backend.
fn load_store() -> Result<Value, String> {
    backend::run_json(&["desktop", "get"])
}

/// Writes the whole store back; only the caller's list differs from what
/// `desktop get` returned, so every other key survives untouched.
fn save_store(store: &Value) -> Result<(), String> {
    let text = serde_json::to_string(store).map_err(|err| err.to_string())?;
    backend::run(&["desktop", "save", &text])?;
    Ok(())
}

fn object_rows(store: &Value, path: &str) -> Vec<Map<String, Value>> {
    path_get(store, path)
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_object().cloned())
                .collect()
        })
        .unwrap_or_default()
}

fn write_rows(store: &mut Value, path: &str, rows: &[Map<String, Value>]) {
    let items: Vec<Value> = rows.iter().map(|row| Value::Object(row.clone())).collect();
    path_set(store, path, Value::Array(items));
}

fn str_field(row: &Map<String, Value>, key: &str) -> String {
    row.get(key)
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------------
// TextField plumbing.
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
// Shared widgets, styled after the main.rs sidebar buttons.
// ---------------------------------------------------------------------------

/// Solid accent button (Save).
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

/// Outlined ghost button (Revert, Clear all, Add, ...).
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

/// Per-row remove button (the QML pages' paired minus).
fn remove_button(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(32.))
        .h(px(32.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .text_color(rgba(DIM))
        .child(t("\u{2212}"))
}

/// A selectable chip / segmented member: accent when selected.
fn chip(id: impl Into<ElementId>, label: &str, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(if selected {
            rgba(ACCENT)
        } else {
            rgba(FIELD_BORDER)
        })
        .bg(if selected {
            rgba(ACCENT)
        } else {
            rgba(CHIP_BG)
        })
        .text_color(if selected { rgba(ON_ACCENT) } else { rgba(DIM) })
        .child(label.to_string())
}

fn page_header(title: &str, blurb: &str) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(20.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgba(TEXT))
                .child(title.to_string()),
        )
        .child(div().text_color(rgba(DIM)).child(blurb.to_string()))
}

/// The Save/Revert row shared (in shape) by all four pages.
fn save_revert_row<V: 'static>(
    cx: &mut Context<V>,
    on_save: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_revert: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .gap_2()
        .child(
            ghost_button("revert", t("Revert"))
                .on_click(cx.listener(move |this, _event, _window, cx| on_revert(this, cx))),
        )
        .child(
            solid_button("save", t("Save"))
                .on_click(cx.listener(move |this, _event, _window, cx| on_save(this, cx))),
        )
}

fn notice_line(notice: &str, is_error: bool) -> impl IntoElement {
    div().child(
        div()
            .text_size(px(13.))
            .text_color(if is_error { rgba(ERR) } else { rgba(DIM) })
            .child(notice.to_string()),
    )
}

fn empty_line(text: &str) -> impl IntoElement {
    div().py_4().text_color(rgba(FAINT)).child(text.to_string())
}

fn card_header(title: &str, count: usize, noun: &str) -> gpui::AnyElement {
    div()
        .flex()
        .justify_between()
        .items_center()
        .child(
            div()
                .font_weight(FontWeight::BOLD)
                .text_color(rgba(TEXT))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgba(FAINT))
                .child(format!(
                    "{count} {noun}{}",
                    if count == 1 { "" } else { "S" }
                )),
        )
        .into_any()
}

/// The Picker overlay's filtering (Picker.qml `shown`): the needle
/// matches the raw key or its display label, case-insensitively.
fn picker_shown(options: &[(String, String)], query: &str) -> Vec<(String, String)> {
    let needle = query.to_lowercase();
    options
        .iter()
        .filter(|(key, label)| {
            needle.is_empty()
                || key.to_lowercase().contains(&needle)
                || label.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

/// The open-window classes from a `wm` topic frame (AppOverridesPage.qml
/// `openClasses`): app ids, deduped, sorted.
fn dedup_open_classes(frame: &Value) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<String> = frame
        .get("windows")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("appId").and_then(|v| v.as_str()))
                .filter(|class| !class.is_empty())
                .filter(|class| seen.insert((*class).to_string()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// The Picker foot bar (PickBar.qml): the closed catalogue cell showing
/// the current label and a chevron.
fn pick_bar(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.))
        .px_2()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .text_color(rgba(TEXT))
        .child(div().truncate().child(label.to_string()))
        .child(div().text_color(rgba(FAINT)).child(t("\u{25be}")))
}

/// The shared catalogue overlay (Picker.qml): a 330px card with the
/// title + shown/total count, a filter field, and the option rows.
/// Clicking the scrim dismisses; Enter-to-pick-first and Escape are
/// wired by the owning page (Submitted subscription / key handler).
#[allow(clippy::too_many_arguments)]
fn picker_overlay<E>(
    cx: &mut Context<E>,
    scroll: &ScrollHandle,
    filter: &Entity<TextField>,
    id_prefix: &'static str,
    title: &str,
    options: &[(String, String)],
    current: &str,
    on_pick: impl Fn(&mut E, &mut Context<E>, String) + 'static,
    on_dismiss: impl Fn(&mut E, &mut Context<E>) + 'static,
) -> gpui::AnyElement
where
    E: 'static,
{
    let on_pick = std::rc::Rc::new(on_pick);
    let shown = picker_shown(options, &field_text(filter, cx));
    let total = options.len();
    let shown_count = shown.len();
    let mut list = div()
        .id((id_prefix, 0u64))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .gap_1();
    for (index, (key, label)) in shown.iter().enumerate() {
        let selected = key == current;
        let picked = key.clone();
        let on_pick = on_pick.clone();
        list = list.child(
            div()
                .id((id_prefix, index as u64 + 1))
                .h(px(30.))
                .px_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .rounded_md()
                .cursor_pointer()
                .bg(rgba(if selected { ACCENT } else { CHIP_BG }))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    on_pick(this, cx, picked.clone());
                }))
                .child(
                    div()
                        .truncate()
                        .text_color(rgba(if selected { ON_ACCENT } else { TEXT }))
                        .child(label.clone()),
                )
                .child(if selected {
                    div()
                        .text_size(px(9.))
                        .text_color(rgba(ON_ACCENT))
                        .child(t("\u{25cf}"))
                } else {
                    div()
                }),
        );
    }
    div()
        .absolute()
        .inset_0()
        .bg(rgba(0x000000a6))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| on_dismiss(this, cx)),
        )
        .child(
            div()
                .id((id_prefix, 999u64))
                .w(px(330.))
                .h(px(330.))
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(rgba(0x21252fff))
                .border_1()
                .border_color(rgba(FIELD_BORDER))
                .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgba(TEXT))
                                .child(title.to_uppercase()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_family("monospace")
                                .text_color(rgba(FAINT))
                                .child(format!("{shown_count} / {total}")),
                        ),
                )
                .child(div().child(filter.clone()))
                .child(list),
        )
        .into_any()
}

// ---------------------------------------------------------------------------
// SessionPage: desktop.autostart[] + desktop.env[]
// ---------------------------------------------------------------------------

struct CmdRow {
    raw: Map<String, Value>,
    field: Entity<TextField>,
}

struct EnvRow {
    raw: Map<String, Value>,
    key_field: Entity<TextField>,
    value_field: Entity<TextField>,
}

pub struct SessionPage {
    store: Value,
    loaded: bool,
    notice: String,
    notice_error: bool,
    scroll: ScrollHandle,
    cmds: Vec<CmdRow>,
    envs: Vec<EnvRow>,
    autostart_supported: bool,
    environment_supported: bool,
}

impl SessionPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut page = SessionPage {
            store: json!({}),
            loaded: false,
            notice: String::new(),
            notice_error: false,
            scroll: ScrollHandle::new(),
            cmds: Vec::new(),
            envs: Vec::new(),
            autostart_supported: true,
            environment_supported: true,
        };
        page.reload(cx);
        // modelsKey gating (QML SessionPage): dead keys hide a card's
        // rows and mark it NOT AVAILABLE.
        crate::live::subscribe_topic(cx, "settings", |this, cx, frame| {
            let dead: Vec<String> = frame
                .get("deadKeys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            this.autostart_supported = !dead.iter().any(|k| k == "desktop.autostart");
            this.environment_supported = !dead.iter().any(|k| k == "desktop.env");
            cx.notify();
        });
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        match load_store() {
            Ok(store) => {
                self.store = store;
                self.loaded = true;
                self.notice_error = false;
                self.build_rows(cx);
            }
            Err(err) => {
                // Keep whatever state we had; only the first load lands here
                // with empty rows, and Save stays guarded by `loaded`.
                self.notice = format!("Could not load the session store: {err}");
                self.notice_error = true;
            }
        }
    }

    fn build_rows(&mut self, cx: &mut Context<Self>) {
        self.cmds = path_get(&self.store, "desktop.autostart")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| match item {
                        Value::Object(map) => Some(map.clone()),
                        // Tolerate a bare string entry; the stored shape is
                        // {command}, so reads accept both, writes use objects.
                        Value::String(command) => {
                            let mut map = Map::new();
                            map.insert("command".to_string(), json!(command));
                            Some(map)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
            .into_iter()
            .map(|raw| {
                let initial = str_field(&raw, "command");
                CmdRow {
                    raw,
                    field: make_field(cx, t("command to run (e.g. nm-applet)"), &initial),
                }
            })
            .collect();
        self.envs = object_rows(&self.store, "desktop.env")
            .into_iter()
            .map(|raw| EnvRow {
                key_field: make_field(
                    cx,
                    "NAME (e.g. MOZ_ENABLE_WAYLAND)",
                    &str_field(&raw, "key"),
                ),
                value_field: make_field(cx, t("value (e.g. 1)"), &str_field(&raw, "value")),
                raw,
            })
            .collect();
    }

    fn sync_cmds(&mut self, cx: &mut Context<Self>) {
        for row in &mut self.cmds {
            let text = field_text(&row.field, cx);
            row.raw.insert("command".to_string(), json!(text));
        }
    }

    fn sync_envs(&mut self, cx: &mut Context<Self>) {
        for row in &mut self.envs {
            let key = field_text(&row.key_field, cx);
            let value = field_text(&row.value_field, cx);
            row.raw.insert("key".to_string(), json!(key));
            row.raw.insert("value".to_string(), json!(value));
        }
    }

    fn set_notice(&mut self, text: &str, error: bool) {
        self.notice = text.to_string();
        self.notice_error = error;
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            self.set_notice("Store not loaded yet; use Revert to retry.", true);
            cx.notify();
            return;
        }
        self.sync_cmds(cx);
        self.sync_envs(cx);
        let mut store = self.store.clone();
        let cmds: Vec<Map<String, Value>> = self.cmds.iter().map(|row| row.raw.clone()).collect();
        let envs: Vec<Map<String, Value>> = self.envs.iter().map(|row| row.raw.clone()).collect();
        write_rows(&mut store, "desktop.autostart", &cmds);
        write_rows(&mut store, "desktop.env", &envs);
        match save_store(&store) {
            Ok(()) => {
                self.store = store;
                self.set_notice("Saved. Takes effect at the next login.", false);
            }
            Err(err) => self.set_notice(&format!("Save failed: {err}"), true),
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        if self.loaded && !self.notice_error {
            self.set_notice("Reverted to the saved store.", false);
        }
        cx.notify();
    }

    fn add_cmd(&mut self, cx: &mut Context<Self>) {
        self.sync_cmds(cx);
        let mut raw = Map::new();
        raw.insert("command".to_string(), json!(""));
        self.cmds.push(CmdRow {
            raw,
            field: make_field(cx, t("command to run (e.g. nm-applet)"), ""),
        });
        cx.notify();
    }

    fn remove_cmd(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_cmds(cx);
        if index < self.cmds.len() {
            self.cmds.remove(index);
        }
        cx.notify();
    }

    fn clear_cmds(&mut self, cx: &mut Context<Self>) {
        self.cmds.clear();
        cx.notify();
    }

    fn add_env(&mut self, cx: &mut Context<Self>) {
        self.sync_envs(cx);
        let mut raw = Map::new();
        raw.insert("key".to_string(), json!(""));
        raw.insert("value".to_string(), json!(""));
        self.envs.push(EnvRow {
            key_field: make_field(cx, t("NAME (e.g. MOZ_ENABLE_WAYLAND)"), ""),
            value_field: make_field(cx, t("value (e.g. 1)"), ""),
            raw,
        });
        cx.notify();
    }

    fn remove_env(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_envs(cx);
        if index < self.envs.len() {
            self.envs.remove(index);
        }
        cx.notify();
    }

    fn clear_envs(&mut self, cx: &mut Context<Self>) {
        self.envs.clear();
        cx.notify();
    }

    fn cmd_row_view(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().flex_1().child(self.cmds[index].field.clone()))
            .child(
                remove_button(("cmd-remove", index as u64)).on_click(
                    cx.listener(move |this, _event, _window, cx| this.remove_cmd(cx, index)),
                ),
            )
    }

    fn env_row_view(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().flex_1().child(self.envs[index].key_field.clone()))
            .child(div().flex_1().child(self.envs[index].value_field.clone()))
            .child(
                remove_button(("env-remove", index as u64)).on_click(
                    cx.listener(move |this, _event, _window, cx| this.remove_env(cx, index)),
                ),
            )
    }
}

impl Render for SessionPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut login_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .opacity(if self.autostart_supported { 1.0 } else { 0.62 })
            .child(if self.autostart_supported {
                card_header("AT LOGIN", self.cmds.len(), "ENTRY")
            } else {
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child(t("AT LOGIN")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(t("NOT AVAILABLE")),
                    )
                    .into_any()
            })
            .child(if self.autostart_supported {
                div()
                    .flex()
                    .gap_2()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(t("commands run at login")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(ghost_button("clear-cmds", t("CLEAR ALL")).on_click(
                                cx.listener(|this, _event, _window, cx| this.clear_cmds(cx)),
                            ))
                            .child(ghost_button("add-cmd", t("+ Add")).on_click(
                                cx.listener(|this, _event, _window, cx| this.add_cmd(cx)),
                            )),
                    )
                    .into_any()
            } else {
                div().into_any()
            });
        if !self.autostart_supported {
            login_card = login_card.child(empty_line(
                "The current session provider cannot add login commands.",
            ));
        } else if self.cmds.is_empty() {
            login_card = login_card.child(empty_line(
                "No autostart commands yet. Add one to get started.",
            ));
        }
        if self.autostart_supported {
            for index in 0..self.cmds.len() {
                login_card = login_card.child(self.cmd_row_view(index, cx));
            }
        }

        let mut env_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .opacity(if self.environment_supported {
                1.0
            } else {
                0.62
            })
            .child(if self.environment_supported {
                card_header("ENVIRONMENT", self.envs.len(), "ENTRY")
            } else {
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child(t("ENVIRONMENT")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(t("NOT AVAILABLE")),
                    )
                    .into_any()
            })
            .child(if self.environment_supported {
                div()
                    .flex()
                    .gap_2()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(t("variables exported to the session")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(ghost_button("clear-envs", t("CLEAR ALL")).on_click(
                                cx.listener(|this, _event, _window, cx| this.clear_envs(cx)),
                            ))
                            .child(ghost_button("add-env", t("+ Add")).on_click(
                                cx.listener(|this, _event, _window, cx| this.add_env(cx)),
                            )),
                    )
                    .into_any()
            } else {
                div().into_any()
            });
        if !self.environment_supported {
            env_card = env_card.child(empty_line(
                "The current session provider cannot set environment variables.",
            ));
        } else if self.envs.is_empty() {
            env_card = env_card.child(empty_line(
                "No custom variables yet. Add one to get started.",
            ));
        }
        if self.environment_supported {
            for index in 0..self.envs.len() {
                env_card = env_card.child(self.env_row_view(index, cx));
            }
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(page_header(
                "Session",
                "What runs at login, and the variables your session exports.",
            ))
            .child(save_revert_row(
                cx,
                |this, cx| this.save(cx),
                |this, cx| this.revert(cx),
            ))
            .child(notice_line(&self.notice, self.notice_error))
            .child(
                div()
                    .id("session-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .items_start()
                            .child(login_card.flex_1().min_w_0())
                            .child(env_card.flex_1().min_w_0()),
                    ),
            )
    }
}

// ---------------------------------------------------------------------------
// WindowRulesPage: desktop.windowRules[]
// ---------------------------------------------------------------------------

/// Fallback catalogue from WindowRulesPage.qml, used until (or unless) the
/// daemon settings snapshot arrives with the provider's own list.
const FALLBACK_ACTIONS: &[&str] = &[
    "float",
    "tile",
    "pin",
    "fullscreen",
    "maximize",
    "center",
    "size",
    "move",
    "workspace",
    "opacity",
    "noblur",
    "noborder",
    "noshadow",
    "norounding",
    "nodim",
    "noanim",
    "opaque",
    "xray",
    "nofocus",
    "stayfocused",
    "keepaspectratio",
    "pseudo",
    "immediate",
    "idleinhibit",
    "suppressevent",
];

/// id -> label across every provider's vocabulary (WindowRulesPage.qml).
fn action_label(key: &str) -> String {
    let label = match key {
        "float" => "Float",
        "tile" => "Tile",
        "pin" => "Pin",
        "fullscreen" => "Fullscreen",
        "maximize" => "Maximize",
        "center" => "Centre",
        "size" => "Size (WxH)",
        "move" => "Move (X,Y)",
        "workspace" => "Workspace",
        "opacity" => "Opacity",
        "noblur" => "No blur",
        "blur" => "Blur",
        "noborder" => "No border",
        "noshadow" => "No shadow",
        "norounding" => "Square corners",
        "nodim" => "Never dim",
        "noanim" => "No animations",
        "opaque" => "Force opaque",
        "xray" => "X-ray",
        "nofocus" => "Never take focus",
        "stayfocused" => "Hold focus (dialogs)",
        "keepaspectratio" => "Keep aspect ratio",
        "pseudo" => "Pseudo-tile",
        "immediate" => "Immediate (tearing)",
        "idleinhibit" => "Block idle/sleep",
        "suppressevent" => "Ignore app request",
        "columnwidth" => "Default column width",
        "minsize" => "Minimum size",
        "maxsize" => "Maximum size",
        "scrollfactor" => "Scroll factor",
        "tiledstate" => "Tiled state",
        "babaisfloat" => "Float animation",
        "blockout" => "Hide from screencasts",
        other => return other.to_string(),
    };
    label.to_string()
}

#[derive(Clone, Copy, PartialEq)]
enum ValueKind {
    None,
    Text(&'static str),
    IdleInhibit,
    SuppressEvent,
}

fn value_kind(action: &str) -> ValueKind {
    match action {
        "opacity" => ValueKind::Text("0.0 - 1.0"),
        "size" => ValueKind::Text("1200x800"),
        "move" => ValueKind::Text("100,60"),
        "workspace" => ValueKind::Text("2"),
        "columnwidth" => ValueKind::Text("0.5"),
        "minsize" => ValueKind::Text("800x600"),
        "maxsize" => ValueKind::Text("1600x1200"),
        "scrollfactor" => ValueKind::Text("1.5"),
        "idleinhibit" => ValueKind::IdleInhibit,
        "suppressevent" => ValueKind::SuppressEvent,
        _ => ValueKind::None,
    }
}

fn action_value_default(action: &str) -> &'static str {
    match action {
        "idleinhibit" => "always",
        "suppressevent" => "maximize",
        _ => "",
    }
}

const IDLE_OPTIONS: &[(&str, &str)] = &[
    ("always", "Always"),
    ("focus", "Focus"),
    ("fullscreen", "Fullscreen"),
];

const SUPPRESS_OPTIONS: &[(&str, &str)] = &[
    ("maximize", "Maximize"),
    ("fullscreen", "Fullscreen"),
    ("activate", "Activate"),
    ("activatefocus", "Activate focus"),
];

struct RuleRow {
    raw: Map<String, Value>,
    class_field: Entity<TextField>,
    title_field: Entity<TextField>,
    /// Present only while the action takes a free-form text value.
    value_field: Option<Entity<TextField>>,
}

pub struct WindowRulesPage {
    store: Value,
    loaded: bool,
    notice: String,
    notice_error: bool,
    scroll: ScrollHandle,
    rows: Vec<RuleRow>,
    action_keys: Vec<String>,
    picker_row: Option<usize>,
    picker_scroll: ScrollHandle,
    picker_filter: Entity<TextField>,
    _picker_filter_sub: Subscription,
    _picker_submit_sub: Subscription,
}

impl WindowRulesPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let picker_filter = cx.new(|cx| TextField::new(cx, "Filter\u{2026}"));
        let picker_filter_sub = cx.observe(&picker_filter, |_this, _entity, cx| {
            cx.notify();
        });
        let picker_submit_sub = cx.subscribe(
            &picker_filter,
            |this: &mut Self, _field, _event: &Submitted, cx| {
                this.pick_first_picker(cx);
            },
        );
        let mut page = WindowRulesPage {
            store: json!({}),
            loaded: false,
            notice: String::new(),
            notice_error: false,
            scroll: ScrollHandle::new(),
            rows: Vec::new(),
            // The daemon frame may not answer (or may carry no list yet);
            // the QML fallback covers both until it does. One snapshot on
            // open is the slice's substitute for the live subscription.
            action_keys: backend::daemon_subscribe_snapshot("settings")
                .ok()
                .and_then(|frame| {
                    frame.get("windowRuleActions")?.as_array().map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                })
                .filter(|keys| !keys.is_empty())
                .unwrap_or_else(|| FALLBACK_ACTIONS.iter().map(|key| key.to_string()).collect()),
            picker_row: None,
            picker_scroll: ScrollHandle::new(),
            picker_filter,
            _picker_filter_sub: picker_filter_sub,
            _picker_submit_sub: picker_submit_sub,
        };
        page.reload(cx);
        // The action catalogue follows the live settings frame (QML's
        // Settings.windowRuleActions); the snapshot above only seeds it.
        crate::live::subscribe_topic(cx, "settings", |this, cx, frame| {
            if let Some(keys) = frame
                .get("windowRuleActions")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .filter(|keys| !keys.is_empty())
            {
                this.action_keys = keys;
                cx.notify();
            }
        });
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        match load_store() {
            Ok(store) => {
                self.store = store;
                self.loaded = true;
                self.notice_error = false;
                self.picker_row = None;
                self.build_rows(cx);
            }
            Err(err) => {
                self.notice = format!("Could not load the window-rules store: {err}");
                self.notice_error = true;
            }
        }
    }

    fn build_rows(&mut self, cx: &mut Context<Self>) {
        self.rows = object_rows(&self.store, "desktop.windowRules")
            .into_iter()
            .map(|raw| {
                let value_field = match value_kind(&str_field(&raw, "action")) {
                    ValueKind::Text(hint) => Some(make_field(cx, hint, &str_field(&raw, "value"))),
                    _ => None,
                };
                RuleRow {
                    class_field: make_field(
                        cx,
                        "Match class (e.g. firefox)",
                        &str_field(&raw, "class"),
                    ),
                    title_field: make_field(
                        cx,
                        "Match title (e.g. Picture-in-Picture)",
                        &str_field(&raw, "title"),
                    ),
                    value_field,
                    raw,
                }
            })
            .collect();
    }

    fn sync_row(&mut self, cx: &mut Context<Self>, index: usize) {
        if let Some(row) = self.rows.get_mut(index) {
            let class = field_text(&row.class_field, cx);
            let title = field_text(&row.title_field, cx);
            row.raw.insert("class".to_string(), json!(class));
            row.raw.insert("title".to_string(), json!(title));
            if matches!(
                value_kind(&str_field(&row.raw, "action")),
                ValueKind::Text(_)
            ) {
                if let Some(field) = &row.value_field {
                    let value = field_text(field, cx);
                    row.raw.insert("value".to_string(), json!(value));
                }
            }
        }
    }

    fn sync_all(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.rows.len() {
            self.sync_row(cx, index);
        }
    }

    fn set_notice(&mut self, text: &str, error: bool) {
        self.notice = text.to_string();
        self.notice_error = error;
    }

    /// Switching action resets the value to that action's default and
    /// rebuilds the value field for the new kind (QML setAction).
    fn set_action(&mut self, cx: &mut Context<Self>, index: usize, key: &str) {
        self.sync_row(cx, index);
        let default = action_value_default(key);
        if let Some(row) = self.rows.get_mut(index) {
            row.raw.insert("action".to_string(), json!(key));
            row.raw.insert("value".to_string(), json!(default));
            row.value_field = match value_kind(key) {
                ValueKind::Text(hint) => Some(make_field(cx, hint, default)),
                _ => None,
            };
        }
        self.picker_row = None;
        cx.notify();
    }

    fn set_value(&mut self, cx: &mut Context<Self>, index: usize, value: &str) {
        self.sync_row(cx, index);
        if let Some(row) = self.rows.get_mut(index) {
            row.raw.insert("value".to_string(), json!(value));
        }
        cx.notify();
    }

    /// Opens the action Picker for a row (QML `openPicker`): clears the
    /// filter and focuses it.
    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>, index: usize) {
        self.sync_row(cx, index);
        self.picker_row = Some(index);
        set_field_text(&self.picker_filter.clone(), cx, "");
        let handle = self.picker_filter.read(cx).focus_handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.picker_row = None;
        cx.notify();
    }

    /// Enter takes the top match (Picker.qml `Keys.onReturnPressed`).
    fn pick_first_picker(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.picker_row else {
            return;
        };
        let options: Vec<(String, String)> = self
            .action_keys
            .iter()
            .map(|key| (key.clone(), action_label(key)))
            .collect();
        let shown = picker_shown(&options, &field_text(&self.picker_filter, cx));
        if let Some((key, _label)) = shown.into_iter().next() {
            self.set_action(cx, index, &key);
        }
    }

    fn on_picker_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.picker_row.is_some() && event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.picker_row = None;
            cx.notify();
        }
    }

    fn add_rule(&mut self, cx: &mut Context<Self>) {
        self.sync_all(cx);
        let mut raw = Map::new();
        raw.insert("class".to_string(), json!(""));
        raw.insert("title".to_string(), json!(""));
        raw.insert("action".to_string(), json!("float"));
        raw.insert("value".to_string(), json!(""));
        self.rows.push(RuleRow {
            class_field: make_field(cx, t("Match class (e.g. firefox)"), ""),
            title_field: make_field(cx, t("Match title (e.g. Picture-in-Picture)"), ""),
            value_field: None,
            raw,
        });
        cx.notify();
    }

    fn remove_rule(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_all(cx);
        if index < self.rows.len() {
            self.rows.remove(index);
        }
        if self.picker_row == Some(index) {
            self.picker_row = None;
        } else if let Some(open) = self.picker_row {
            if open > index {
                self.picker_row = Some(open - 1);
            }
        }
        cx.notify();
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.rows.clear();
        self.picker_row = None;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            self.set_notice("Store not loaded yet; use Revert to retry.", true);
            cx.notify();
            return;
        }
        self.sync_all(cx);
        let mut store = self.store.clone();
        let rows: Vec<Map<String, Value>> = self.rows.iter().map(|row| row.raw.clone()).collect();
        write_rows(&mut store, "desktop.windowRules", &rows);
        match save_store(&store) {
            Ok(()) => {
                self.store = store;
                self.set_notice("Saved.", false);
            }
            Err(err) => self.set_notice(&format!("Save failed: {err}"), true),
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        if self.loaded && !self.notice_error {
            self.set_notice("Reverted to the saved store.", false);
        }
        cx.notify();
    }

    fn enum_row_view(
        &self,
        index: usize,
        options: &[(&str, &str)],
        current_key: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut row = div().flex().gap_1().flex_wrap();
        for (option_index, (key, label)) in options.iter().enumerate() {
            let key = key.to_string();
            row = row.child(
                chip(
                    ("wr-value", index as u64 * 32 + option_index as u64),
                    label,
                    key == current_key,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.set_value(cx, index, &key);
                })),
            );
        }
        row
    }

    fn rule_view(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let row = &self.rows[index];
        let action = str_field(&row.raw, "action");
        let kind = value_kind(&action);

        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(row.class_field.clone()))
                    .child(div().flex_1().child(row.title_field.clone()))
                    .child(remove_button(("wr-remove", index as u64)).on_click(
                        cx.listener(move |this, _event, _window, cx| this.remove_rule(cx, index)),
                    )),
            );

        let mut action_row =
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().child(
                    pick_bar(("wr-action", index as u64 * 32), &action_label(&action)).on_click(
                        cx.listener(move |this, _event, window, cx| {
                            this.open_picker(window, cx, index);
                        }),
                    ),
                ));
        match kind {
            ValueKind::Text(_) => {
                if let Some(field) = &row.value_field {
                    action_row = action_row.child(div().w(px(180.)).child(field.clone()));
                }
            }
            ValueKind::IdleInhibit => {
                let current = str_field(&row.raw, "value");
                action_row = action_row.child(self.enum_row_view(
                    index,
                    IDLE_OPTIONS,
                    if current.is_empty() {
                        "always"
                    } else {
                        &current
                    },
                    cx,
                ));
            }
            ValueKind::SuppressEvent => {
                let current = str_field(&row.raw, "value");
                action_row = action_row.child(self.enum_row_view(
                    index,
                    SUPPRESS_OPTIONS,
                    if current.is_empty() {
                        "maximize"
                    } else {
                        &current
                    },
                    cx,
                ));
            }
            ValueKind::None => {}
        }
        card = card.child(action_row);

        card
    }
}

impl Render for WindowRulesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col().gap_2();
        if self.rows.is_empty() {
            list = list.child(empty_line(
                "No custom rules yet. Add one to override how a specific window opens.",
            ));
        }
        for index in 0..self.rows.len() {
            list = list.child(self.rule_view(index, cx));
        }

        let mut root = div()
            .relative()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_picker_key(event, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(page_header(
                "Window Rules",
                "Rules for how one window opens, applied on Save.",
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(format!(
                                "{} RULE{}",
                                self.rows.len(),
                                if self.rows.len() == 1 { "" } else { "S" }
                            )),
                    )
                    .child(
                        ghost_button("wr-clear", t("CLEAR ALL"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.clear_all(cx))),
                    )
                    .child(
                        ghost_button("wr-add", t("+ Rule"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.add_rule(cx))),
                    ),
            )
            .child(save_revert_row(
                cx,
                |this, cx| this.save(cx),
                |this, cx| this.revert(cx),
            ))
            .child(notice_line(&self.notice, self.notice_error))
            .child(
                div()
                    .id("wr-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(list),
            );
        if self.picker_row.is_some() {
            let current = self
                .picker_row
                .and_then(|index| self.rows.get(index))
                .map(|row| str_field(&row.raw, "action"))
                .unwrap_or_default();
            let options: Vec<(String, String)> = self
                .action_keys
                .iter()
                .map(|key| (key.clone(), action_label(key)))
                .collect();
            root = root.child(picker_overlay(
                cx,
                &self.picker_scroll,
                &self.picker_filter,
                "wr-picker",
                "Action",
                &options,
                &current,
                |this: &mut Self, cx, key: String| {
                    if let Some(index) = this.picker_row {
                        this.set_action(cx, index, &key);
                    }
                },
                |this: &mut Self, cx| this.close_picker(cx),
            ));
        }
        root
    }
}

// ---------------------------------------------------------------------------
// AppOverridesPage: desktop.appOverrides[]
// ---------------------------------------------------------------------------

struct OvRow {
    raw: Map<String, Value>,
    class_field: Entity<TextField>,
    title_field: Entity<TextField>,
    slider_cells: [std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>; 3],
}

/// Drag payload for the opacity slider.
#[derive(Clone)]
struct SliderDrag {
    index: usize,
    #[allow(dead_code)]
    position: gpui::Point<Pixels>,
}

impl SliderDrag {
    fn with_position(mut self, position: gpui::Point<Pixels>) -> Self {
        self.position = position;
        self
    }
}

impl Render for SliderDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Records a slider track's painted bounds each frame
/// (the page_gpu BoundsRecorder pattern).
struct BoundsRecorder {
    inner: gpui::Stateful<gpui::Div>,
    cell: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
}

impl gpui::Element for BoundsRecorder {
    type RequestLayoutState = <gpui::Stateful<gpui::Div> as gpui::Element>::RequestLayoutState;
    type PrepaintState = <gpui::Stateful<gpui::Div> as gpui::Element>::PrepaintState;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        self.inner.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Self::PrepaintState {
        *self.cell.borrow_mut() = Some(bounds);
        self.inner
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.inner.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

/// The numeric value of a field, or None for inherit (missing or the -1
/// sentinel — 0 is a legal custom value, distinct from -1).
fn num_get(row: &Map<String, Value>, key: &str) -> Option<f64> {
    row.get(key)
        .and_then(|value| value.as_f64())
        .filter(|value| *value >= 0.0)
}

fn num_default(key: &str) -> f64 {
    match key {
        "opacity" => 0.9,
        "rounding" => 8.0,
        _ => 2.0,
    }
}

const EFFECT_FIELDS: &[(&str, &str)] = &[
    ("blur", "Blur"),
    ("shadow", "Shadow"),
    ("dim", "Dim inactive"),
    ("anim", "Animations"),
    ("opaque", "Force opaque"),
];

pub struct AppOverridesPage {
    store: Value,
    loaded: bool,
    notice: String,
    notice_error: bool,
    scroll: ScrollHandle,
    rows: Vec<OvRow>,
    open_classes: Vec<String>,
    picker_open: bool,
    picker_scroll: ScrollHandle,
    picker_filter: Entity<TextField>,
    _picker_filter_sub: Subscription,
    _picker_submit_sub: Subscription,
}

impl AppOverridesPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let picker_filter = cx.new(|cx| TextField::new(cx, "Filter\u{2026}"));
        let picker_filter_sub = cx.observe(&picker_filter, |_this, _entity, cx| {
            cx.notify();
        });
        let picker_submit_sub = cx.subscribe(
            &picker_filter,
            |this: &mut Self, _field, _event: &Submitted, cx| {
                this.pick_first_picker(cx);
            },
        );
        let open_classes = backend::daemon_subscribe_snapshot("wm")
            .map(|frame| dedup_open_classes(&frame))
            .unwrap_or_default();
        let mut page = AppOverridesPage {
            store: json!({}),
            loaded: false,
            notice: String::new(),
            notice_error: false,
            scroll: ScrollHandle::new(),
            rows: Vec::new(),
            open_classes,
            picker_open: false,
            picker_scroll: ScrollHandle::new(),
            picker_filter,
            _picker_filter_sub: picker_filter_sub,
            _picker_submit_sub: picker_submit_sub,
        };
        page.reload(cx);
        // Open windows stream on the `wm` topic (QML Settings.windows);
        // the snapshot above only seeds the FROM WINDOW button.
        crate::live::subscribe_topic(cx, "wm", |this, cx, frame| {
            let classes = dedup_open_classes(&frame);
            if classes != this.open_classes {
                this.open_classes = classes;
                cx.notify();
            }
        });
        page
    }

    fn new_row(cx: &mut Context<Self>, raw: Map<String, Value>) -> OvRow {
        OvRow {
            class_field: make_field(cx, t("Match class (e.g. kitty)"), &str_field(&raw, "class")),
            title_field: make_field(cx, t("Match title (optional)"), &str_field(&raw, "title")),
            slider_cells: std::array::from_fn(|_| std::rc::Rc::new(std::cell::RefCell::new(None))),
            raw,
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        match load_store() {
            Ok(store) => {
                self.store = store;
                self.loaded = true;
                self.notice_error = false;
                self.picker_open = false;
                self.rows = object_rows(&self.store, "desktop.appOverrides")
                    .into_iter()
                    .map(|raw| Self::new_row(cx, raw))
                    .collect();
            }
            Err(err) => {
                self.notice = format!("Could not load the app-overrides store: {err}");
                self.notice_error = true;
            }
        }
    }

    fn set_notice(&mut self, text: &str, error: bool) {
        self.notice = text.to_string();
        self.notice_error = error;
    }

    /// Folds the text fields into the record maps. A numeric field that
    /// fails to parse keeps its previous stored value and is reported.
    fn sync_row(&mut self, cx: &mut Context<Self>, index: usize) {
        let warning = {
            let Some(row) = self.rows.get_mut(index) else {
                return;
            };
            let class = field_text(&row.class_field, cx);
            let title = field_text(&row.title_field, cx);
            row.raw.insert("class".to_string(), json!(class));
            row.raw.insert("title".to_string(), json!(title));

            let warning: Option<String> = None;
            warning
        };
        if let Some(warning) = warning {
            self.set_notice(&warning, true);
        }
    }

    fn sync_all(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.rows.len() {
            self.sync_row(cx, index);
        }
    }

    /// Inherit/Custom segmented: inherit writes the -1 sentinel; custom
    /// seeds the QML customDefault when the record was inheriting
    /// (the old page's amnesia, reproduced).
    fn set_num_mode(&mut self, cx: &mut Context<Self>, index: usize, key: &str, custom: bool) {
        self.sync_row(cx, index);
        let row = &mut self.rows[index];
        if custom {
            let value = num_get(&row.raw, key).unwrap_or_else(|| num_default(key));
            if key == "opacity" {
                row.raw.insert(key.to_string(), json!(value));
            } else {
                row.raw.insert(key.to_string(), json!(value.round() as i64));
            }
        } else {
            row.raw.insert(key.to_string(), json!(-1));
        }
        cx.notify();
    }

    fn set_num_value(&mut self, cx: &mut Context<Self>, index: usize, key: &str, value: f64) {
        if let Some(row) = self.rows.get_mut(index) {
            if key == "opacity" {
                row.raw.insert(key.to_string(), json!(value));
            } else {
                row.raw.insert(key.to_string(), json!(value.round() as i64));
            }
        }
        cx.notify();
    }

    /// Effect cycle (two-state, like the QML segmented control):
    /// effects (blur/shadow/dim/anim) toggle inherit <-> "off", opaque
    /// toggles inherit <-> "on" — the only states the provider honours.
    fn set_effect_value(&mut self, cx: &mut Context<Self>, index: usize, key: &str, value: &str) {
        self.sync_row(cx, index);
        if let Some(row) = self.rows.get_mut(index) {
            row.raw.insert(key.to_string(), json!(value));
        }
        cx.notify();
    }

    fn add_app(&mut self, cx: &mut Context<Self>) {
        self.sync_all(cx);
        // The QML seed IS the per-record default contract: -1 sentinels +
        // "inherit" enums.
        let mut raw = Map::new();
        raw.insert("class".to_string(), json!(""));
        raw.insert("title".to_string(), json!(""));
        raw.insert("opacity".to_string(), json!(-1));
        raw.insert("rounding".to_string(), json!(-1));
        raw.insert("borderSize".to_string(), json!(-1));
        for (key, _) in EFFECT_FIELDS {
            raw.insert(key.to_string(), json!("inherit"));
        }
        self.rows.push(Self::new_row(cx, raw));
        cx.notify();
    }

    /// FROM WINDOW pick: appends a seeded record for the chosen class
    /// (QML `addApp(k)` from the Picker).
    fn add_app_with_class(&mut self, cx: &mut Context<Self>, class: &str) {
        self.sync_all(cx);
        let mut raw = Map::new();
        raw.insert("class".to_string(), json!(class));
        raw.insert("title".to_string(), json!(""));
        raw.insert("opacity".to_string(), json!(-1));
        raw.insert("rounding".to_string(), json!(-1));
        raw.insert("borderSize".to_string(), json!(-1));
        for (key, _) in EFFECT_FIELDS {
            raw.insert(key.to_string(), json!("inherit"));
        }
        self.rows.push(Self::new_row(cx, raw));
        self.picker_open = false;
        cx.notify();
    }

    fn open_window_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_open = true;
        set_field_text(&self.picker_filter.clone(), cx, "");
        let handle = self.picker_filter.read(cx).focus_handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn close_window_picker(&mut self, cx: &mut Context<Self>) {
        self.picker_open = false;
        cx.notify();
    }

    /// Enter takes the top match (Picker.qml `Keys.onReturnPressed`).
    fn pick_first_picker(&mut self, cx: &mut Context<Self>) {
        if !self.picker_open {
            return;
        }
        let options: Vec<(String, String)> = self
            .open_classes
            .iter()
            .map(|class| (class.clone(), class.clone()))
            .collect();
        let shown = picker_shown(&options, &field_text(&self.picker_filter, cx));
        if let Some((class, _label)) = shown.into_iter().next() {
            self.add_app_with_class(cx, &class);
        }
    }

    fn on_picker_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.picker_open && event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.picker_open = false;
            cx.notify();
        }
    }

    fn remove_app(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_all(cx);
        if index < self.rows.len() {
            self.rows.remove(index);
        }
        cx.notify();
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.rows.clear();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            self.set_notice("Store not loaded yet; use Revert to retry.", true);
            cx.notify();
            return;
        }
        self.sync_all(cx);
        let mut store = self.store.clone();
        let rows: Vec<Map<String, Value>> = self.rows.iter().map(|row| row.raw.clone()).collect();
        write_rows(&mut store, "desktop.appOverrides", &rows);
        match save_store(&store) {
            Ok(()) => {
                self.store = store;
                self.set_notice("Saved.", false);
            }
            Err(err) => self.set_notice(&format!("Save failed: {err}"), true),
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        if self.loaded && !self.notice_error {
            self.set_notice("Reverted to the saved store.", false);
        }
        cx.notify();
    }

    fn num_row_view(
        &self,
        index: usize,
        row_index: u64,
        label: &str,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = &self.rows[index];
        let custom_value = num_get(&row.raw, key);
        let custom = custom_value.is_some();
        let mut line = div()
            .flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(92.))
                    .text_color(rgba(DIM))
                    .child(label.to_string()),
            )
            .child(
                chip(("ov-inherit", row_index), t("Inherit"), !custom).on_click(cx.listener(
                    move |this, _event, _window, cx| this.set_num_mode(cx, index, key, false),
                )),
            )
            .child(
                chip(("ov-custom", row_index), t("Custom"), custom).on_click(cx.listener(
                    move |this, _event, _window, cx| this.set_num_mode(cx, index, key, true),
                )),
            );
        if let Some(value) = custom_value {
            if key == "opacity" {
                line = line.child(self.ov_opacity_slider(index, row_index, value, cx));
                line = line.child(
                    div()
                        .w(px(46.))
                        .text_right()
                        .text_color(rgba(TEXT))
                        .child(format!("{}%", (value * 100.0).round() as i64)),
                );
            } else {
                let max = if key == "rounding" { 24.0 } else { 8.0 };
                let current = value.round();
                let dec_key = key;
                let dec_index = index;
                line =
                    line.child(ghost_button(("ov-step-dec", row_index), "−").on_click(
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = this
                                .rows
                                .get(dec_index)
                                .and_then(|r| num_get(&r.raw, dec_key))
                                .unwrap_or(0.0);
                            this.set_num_value(cx, dec_index, dec_key, (cur - 1.0).max(0.0));
                        }),
                    ))
                    .child(
                        div()
                            .w(px(46.))
                            .text_right()
                            .text_color(rgba(TEXT))
                            .child(format!("{}", current as i64)),
                    )
                    .child(
                        ghost_button(("ov-step-inc", row_index), "+").on_click(cx.listener(
                            move |this, _ev, _w, cx| {
                                let cur = this
                                    .rows
                                    .get(dec_index)
                                    .and_then(|r| num_get(&r.raw, dec_key))
                                    .unwrap_or(0.0);
                                this.set_num_value(cx, dec_index, dec_key, (cur + 1.0).min(max));
                            },
                        )),
                    );
            }
        }
        line
    }

    /// Opacity slider over the 20-100 integer-percent domain
    /// (QML Slid), stored back as a fraction.
    fn ov_opacity_slider(
        &self,
        index: usize,
        row_index: u64,
        value: f64,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let cell = self.rows[index].slider_cells[0].clone();
        let frac = (((value * 100.0).round() - 20.0) / 80.0).clamp(0.0, 1.0) as f32;
        fn apply_at(
            this: &mut AppOverridesPage,
            cx: &mut Context<AppOverridesPage>,
            index: usize,
            x: f32,
        ) {
            let cell_ref = this.rows[index].slider_cells[0].clone();
            let bounds_copy = *cell_ref.borrow();
            if let Some(bounds) = bounds_copy {
                let width = f32::from(bounds.size.width);
                if width > 0.0 {
                    let f = ((x - f32::from(bounds.origin.x)) / width).clamp(0.0, 1.0);
                    let percent = (20.0 + f * 80.0).round();
                    this.set_num_value(cx, index, "opacity", percent as f64 / 100.0);
                }
            }
        }
        let track = div()
            .id(("ov-opacity-track", row_index))
            .relative()
            .w(px(180.))
            .h(px(24.))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _w, cx| {
                    apply_at(this, cx, index, f32::from(event.position.x));
                }),
            )
            .on_drag(
                SliderDrag {
                    index,
                    position: gpui::Point::default(),
                },
                |drag, position, _w, cx| cx.new(|_| drag.clone().with_position(position)),
            )
            .on_drag_move(
                cx.listener(|this, event: &gpui::DragMoveEvent<SliderDrag>, _w, cx| {
                    let drag = event.drag(cx).clone();
                    apply_at(this, cx, drag.index, f32::from(event.event.position.x));
                    let _ = drag;
                }),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgba(LINE))
                    .child(
                        div()
                            .h_full()
                            .w(px(180.0 * frac))
                            .rounded_full()
                            .bg(rgba(ACCENT)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(180.0 * frac - 7.0))
                    .top(px(5.))
                    .size(px(14.))
                    .rounded_full()
                    .bg(rgba(TEXT)),
            );
        BoundsRecorder { inner: track, cell }.into_any()
    }

    fn effect_row_view(
        &self,
        index: usize,
        row_index: u64,
        label: &str,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.rows[index]
            .raw
            .get(key)
            .and_then(|value| value.as_str())
            .unwrap_or("inherit")
            .to_string();
        let alt = if key == "opaque" { "on" } else { "off" };
        let alt_label = if key == "opaque" { "On" } else { "Off" };
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(110.))
                    .text_color(rgba(DIM))
                    .child(label.to_string()),
            )
            .child(
                chip(
                    ("ov-effect-inherit", row_index),
                    "Inherit",
                    current == "inherit",
                )
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    this.set_effect_value(cx, index, key, "inherit");
                })),
            )
            .child(
                chip(("ov-effect-alt", row_index), alt_label, current == alt).on_click(
                    cx.listener(move |this, _ev, _w, cx| {
                        this.set_effect_value(cx, index, key, alt);
                    }),
                ),
            )
    }

    fn app_view(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let row = &self.rows[index];
        let base = index as u64 * 64;
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(row.class_field.clone()))
                    .child(div().flex_1().child(row.title_field.clone()))
                    .child(remove_button(("ov-remove", index as u64)).on_click(
                        cx.listener(move |this, _event, _window, cx| this.remove_app(cx, index)),
                    )),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(TEXT))
                    .child(t("LOOK — Inherit follows the global Appearance.")),
            )
            .child(self.num_row_view(index, base, "Opacity", "opacity", cx))
            .child(self.num_row_view(index, base + 1, "Corners", "rounding", cx))
            .child(self.num_row_view(index, base + 2, "Border", "borderSize", cx))
            .child(div().text_size(px(12.)).text_color(rgba(TEXT)).child(
                "EFFECTS — Force opaque removes transparency entirely (overrides Opacity).",
            ));
        for (offset, (key, label)) in EFFECT_FIELDS.iter().enumerate() {
            body =
                body.child(self.effect_row_view(index, base + 3 + offset as u64, label, key, cx));
        }
        body
    }
}

impl Render for AppOverridesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col().gap_3();
        if self.rows.is_empty() {
            list = list.child(empty_line(
                "No app overrides yet. Add one, or pick an open window, to give it its own opacity, corners, blur, and more.",
            ));
        }
        for index in 0..self.rows.len() {
            list = list.child(self.app_view(index, cx));
        }

        let mut root = div()
            .relative()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_picker_key(event, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(page_header(
                "App Overrides",
                "One app's own look. Anything left on Inherit follows the global.",
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(format!(
                                "{} APP{}",
                                self.rows.len(),
                                if self.rows.len() == 1 { "" } else { "S" }
                            )),
                    )
                    .child(if self.open_classes.is_empty() {
                        div().into_any()
                    } else {
                        ghost_button("ov-from-window", t("FROM WINDOW"))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.open_window_picker(window, cx);
                            }))
                            .into_any()
                    })
                    .child(
                        ghost_button("ov-clear", t("CLEAR ALL"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.clear_all(cx))),
                    )
                    .child(
                        ghost_button("ov-add", t("+ App"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.add_app(cx))),
                    ),
            )
            .child(save_revert_row(
                cx,
                |this, cx| this.save(cx),
                |this, cx| this.revert(cx),
            ))
            .child(notice_line(&self.notice, self.notice_error))
            .child(
                div()
                    .id("ov-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(list),
            );
        if self.picker_open {
            let options: Vec<(String, String)> = self
                .open_classes
                .iter()
                .map(|class| (class.clone(), class.clone()))
                .collect();
            root = root.child(picker_overlay(
                cx,
                &self.picker_scroll,
                &self.picker_filter,
                "ov-window-picker",
                "Open Windows",
                &options,
                "",
                |this: &mut Self, cx, class: String| {
                    this.add_app_with_class(cx, &class);
                },
                |this: &mut Self, cx| this.close_window_picker(cx),
            ));
        }
        root
    }
}

// ---------------------------------------------------------------------------
// LayerRulesPage: wm.hyprland.layerRules[]
// ---------------------------------------------------------------------------

/// The seven layer-shell tweaks (LayerRulesPage.qml). Only ignorealpha
/// carries a value (a 0..1 threshold).
const LAYER_ACTIONS: &[(&str, &str)] = &[
    ("blur", "Blur"),
    ("blurpopups", "Blur popups"),
    ("ignorealpha", "Ignore alpha"),
    ("noanim", "No animations"),
    ("dimaround", "Dim around"),
    ("xray", "Blur X-ray"),
    ("abovelock", "Show above lock"),
];

struct LayerRow {
    raw: Map<String, Value>,
    ns_field: Entity<TextField>,
    value_field: Entity<TextField>,
}

/// The provider's layer-rule rows (LayerRulesPage.qml `provRows`):
/// keyed rows without brackets, backed by compositor/host caps, and
/// modelled by the active provider (not dead keys).
fn layer_prov_rows(
    rows: &[Value],
    caps: &Value,
    dead_keys: &[String],
    host_caps: &Value,
) -> Vec<Value> {
    fn host_ok(host_caps: &Value, name: &str) -> bool {
        host_caps
            .get(name)
            .and_then(|cap| cap.get("supported"))
            .and_then(|v| v.as_bool())
            == Some(true)
    }
    rows.iter()
        .filter(|row| {
            let Some(key) = row.get("key").and_then(|v| v.as_str()) else {
                return false;
            };
            if key.contains('[') || dead_keys.iter().any(|dead| dead == key) {
                return false;
            }
            if let Some(cap) = row.get("caps").and_then(|v| v.as_str()) {
                if caps.get(cap).and_then(|v| v.as_bool()) != Some(true) {
                    return false;
                }
            }
            match row.get("hostCaps") {
                Some(Value::String(name)) => {
                    if !host_ok(host_caps, name) {
                        return false;
                    }
                }
                Some(Value::Array(names)) => {
                    for name in names {
                        if let Some(name) = name.as_str() {
                            if !host_ok(host_caps, name) {
                                return false;
                            }
                        }
                    }
                }
                _ => {}
            }
            true
        })
        .cloned()
        .collect()
}

pub struct LayerRulesPage {
    store: Value,
    loaded: bool,
    notice: String,
    notice_error: bool,
    scroll: ScrollHandle,
    rows: Vec<LayerRow>,
    // provider-schema stand-down state (QML `bespoke`/provRows)
    bespoke: bool,
    caps: Value,
    dead_keys: Vec<String>,
    host_caps: Value,
    advanced: bool,
    schema_rows: Vec<Value>,
    provider_text_fields: Vec<(String, Entity<TextField>, bool)>,
    active_drag: Option<String>,
    preview_busy: bool,
    last_previewed: Option<String>,
}

impl PageStore for LayerRulesPage {
    fn draft(&self) -> &Value {
        &self.store
    }
    fn draft_mut(&mut self) -> &mut Value {
        &mut self.store
    }
    fn active_drag(&self) -> Option<&str> {
        self.active_drag.as_deref()
    }
    fn set_active_drag(&mut self, key: Option<String>) {
        self.active_drag = key;
    }
    fn preview_busy(&self) -> bool {
        self.preview_busy
    }
    fn set_preview_busy(&mut self, busy: bool) {
        self.preview_busy = busy;
    }
    fn last_previewed(&self) -> Option<&String> {
        self.last_previewed.as_ref()
    }
    fn set_last_previewed(&mut self, json: Option<String>) {
        self.last_previewed = json;
    }
    fn pull_fields(&mut self, cx: &mut Context<Self>) {
        LayerRulesPage::pull_fields(self, cx);
    }
}

impl LayerRulesPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let all_rows = backend::run_json(&["desktop", "schema"])
            .and_then(|value| {
                value
                    .as_array()
                    .cloned()
                    .ok_or_else(|| "schema".to_string())
            })
            .unwrap_or_default();
        let schema_rows = crate::page_window::schema_rows_for(&all_rows, "layerrules");
        let (caps, dead_keys) = load_gate_snapshot();
        let bespoke = !dead_keys.iter().any(|key| key == "wm.hyprland.layerRules");
        let host_caps = load_host_caps();
        let advanced = load_advanced();

        let mut page = LayerRulesPage {
            store: json!({}),
            loaded: false,
            notice: String::new(),
            notice_error: false,
            scroll: ScrollHandle::new(),
            rows: Vec::new(),
            bespoke,
            caps,
            dead_keys,
            host_caps,
            advanced,
            schema_rows: schema_rows.clone(),
            provider_text_fields: Vec::new(),
            active_drag: None,
            preview_busy: false,
            last_previewed: None,
        };
        page.reload(cx);
        // Provider text/color fields against the freshly loaded store.
        let mut fields: Vec<(String, Entity<TextField>, bool)> = Vec::new();
        for row in &schema_rows {
            let ctl = row.get("ctl").and_then(|v| v.as_str()).unwrap_or("");
            if ctl == "text" || ctl == "color" || (ctl == "pick" && seg_options(row).is_empty()) {
                let key = row.get("key").and_then(|v| v.as_str()).unwrap_or("");
                if key.is_empty() || key.contains('[') {
                    continue;
                }
                let placeholder = row.get("eg").and_then(|v| v.as_str()).unwrap_or("");
                let initial = path_get(&page.store, key)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                fields.push((
                    key.to_string(),
                    make_field(cx, placeholder, &initial),
                    ctl == "color",
                ));
            }
        }
        page.provider_text_fields = fields;
        page.last_previewed = Some(page.store.to_string());
        // Live gate: the bespoke editor stands down the moment the
        // active provider stops modelling wm.hyprland.layerRules.
        crate::live::subscribe_topic(cx, "settings", |this, cx, frame| {
            let (caps, dead_keys) = caps_from_frame(&frame);
            this.bespoke = !dead_keys.iter().any(|key| key == "wm.hyprland.layerRules");
            this.caps = caps;
            this.dead_keys = dead_keys;
            cx.notify();
        });
        page
    }

    pub fn set_advanced(&mut self, advanced: bool, cx: &mut Context<Self>) {
        self.advanced = advanced;
        cx.notify();
    }

    fn pull_fields(&mut self, cx: &mut Context<Self>) {
        pull_provider_fields(self, cx, &self.provider_text_fields.clone());
    }

    fn prov_rows(&self) -> Vec<Value> {
        layer_prov_rows(
            &self.schema_rows,
            &self.caps,
            &self.dead_keys,
            &self.host_caps,
        )
    }

    fn new_row(cx: &mut Context<Self>, raw: Map<String, Value>) -> LayerRow {
        LayerRow {
            ns_field: make_field(
                cx,
                "namespace  (e.g. launcher, overview, bar)",
                &str_field(&raw, "namespace"),
            ),
            value_field: make_field(cx, t("0.0 - 1.0"), &str_field(&raw, "value")),
            raw,
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        match load_store() {
            Ok(store) => {
                self.store = store;
                self.loaded = true;
                self.notice_error = false;
                self.rows = object_rows(&self.store, "wm.hyprland.layerRules")
                    .into_iter()
                    .map(|raw| Self::new_row(cx, raw))
                    .collect();
                sync_provider_fields(self, cx, &self.provider_text_fields.clone());
            }
            Err(err) => {
                self.notice = format!("Could not load the layer-rules store: {err}");
                self.notice_error = true;
            }
        }
    }

    fn set_notice(&mut self, text: &str, error: bool) {
        self.notice = text.to_string();
        self.notice_error = error;
    }

    fn sync_row(&mut self, cx: &mut Context<Self>, index: usize) {
        if let Some(row) = self.rows.get_mut(index) {
            let namespace = field_text(&row.ns_field, cx);
            row.raw.insert("namespace".to_string(), json!(namespace));
            if str_field(&row.raw, "action") == "ignorealpha" {
                let value = field_text(&row.value_field, cx);
                row.raw.insert("value".to_string(), json!(value));
            }
        }
    }

    fn sync_all(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.rows.len() {
            self.sync_row(cx, index);
        }
    }

    /// Switching action seeds ignorealpha's default and clears the value
    /// for every valueless action (QML setAction).
    fn set_action(&mut self, cx: &mut Context<Self>, index: usize, key: &str) {
        self.sync_row(cx, index);
        let value_field = self.rows[index].value_field.clone();
        let row = &mut self.rows[index];
        row.raw.insert("action".to_string(), json!(key));
        let seeded = if key == "ignorealpha" { "0.5" } else { "" };
        row.raw.insert("value".to_string(), json!(seeded));
        set_field_text(&value_field, cx, seeded);
        cx.notify();
    }

    fn add_rule(&mut self, cx: &mut Context<Self>) {
        self.sync_all(cx);
        let mut raw = Map::new();
        raw.insert("namespace".to_string(), json!(""));
        raw.insert("action".to_string(), json!("blur"));
        raw.insert("value".to_string(), json!(""));
        self.rows.push(Self::new_row(cx, raw));
        cx.notify();
    }

    fn remove_rule(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_all(cx);
        if index < self.rows.len() {
            self.rows.remove(index);
        }
        cx.notify();
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.rows.clear();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            self.set_notice("Store not loaded yet; use Revert to retry.", true);
            cx.notify();
            return;
        }
        let mut store = self.store.clone();
        if self.bespoke {
            self.sync_all(cx);
            let rows: Vec<Map<String, Value>> =
                self.rows.iter().map(|row| row.raw.clone()).collect();
            write_rows(&mut store, "wm.hyprland.layerRules", &rows);
        } else {
            self.pull_fields(cx);
            store = self.store.clone();
        }
        match save_store(&store) {
            Ok(()) => {
                self.store = store;
                self.set_notice("Saved.", false);
            }
            Err(err) => self.set_notice(&format!("Save failed: {err}"), true),
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        if self.loaded && !self.notice_error {
            self.set_notice("Reverted to the saved store.", false);
        }
        cx.notify();
    }

    fn rule_view(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let row = &self.rows[index];
        let action = str_field(&row.raw, "action");
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(row.ns_field.clone()))
                    .child(remove_button(("lr-remove", index as u64)).on_click(
                        cx.listener(move |this, _event, _window, cx| this.remove_rule(cx, index)),
                    )),
            );

        let mut chips = div().flex().flex_wrap().gap_1();
        for (option_index, (key, label)) in LAYER_ACTIONS.iter().enumerate() {
            let key = key.to_string();
            chips = chips.child(
                chip(
                    ("lr-action", index as u64 * 16 + option_index as u64),
                    label,
                    key == action,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.set_action(cx, index, &key);
                })),
            );
        }
        card = card.child(chips);

        if action == "ignorealpha" {
            card = card.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("ALPHA")),
                    )
                    .child(div().w(px(150.)).child(row.value_field.clone())),
            );
        }
        card
    }
}

impl Render for LayerRulesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Non-bespoke: the shared schema renderer over the provider's
        // rows, or QML's honest empty state when the capability is
        // present but no editor ships (LayerRulesPage.qml).
        if !self.bespoke {
            let prov_rows = self.prov_rows();
            let fields = self.provider_text_fields.clone();
            let sections = grouped_provider_sections(
                cx,
                &self.store.clone(),
                &prov_rows,
                &fields,
                &Gate {
                    caps: &self.caps.clone(),
                    dead_keys: &self.dead_keys.clone(),
                    host_caps: &self.host_caps.clone(),
                    advanced: self.advanced,
                },
            );
            let mut list = div().flex().flex_col().gap_3();
            if sections.is_empty() {
                if self.caps.get("layerRules").and_then(|v| v.as_bool()) == Some(true) {
                    list = list.child(empty_line(
                        "This compositor supports layer rules but has no editor to show yet.",
                    ));
                }
            } else {
                for section in sections {
                    list = list.child(section);
                }
            }
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(rgba(PAGE_BG))
                .text_color(rgba(TEXT))
                .p_6()
                .gap_3()
                .child(page_header(
                    "Layer Rules",
                    "Layer surfaces by namespace: blur, shadow, opacity and geometry.",
                ))
                .child(save_revert_row(
                    cx,
                    |this, cx| this.save(cx),
                    |this, cx| this.revert(cx),
                ))
                .child(notice_line(&self.notice, self.notice_error))
                .child(
                    div()
                        .id("lr-scroll")
                        .flex_1()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .child(list),
                )
                .into_any();
        }

        let mut list = div().flex().flex_col().gap_2();
        if self.rows.is_empty() {
            list = list.child(empty_line(
                "No custom layer rules yet. Add one to get started.",
            ));
        }
        for index in 0..self.rows.len() {
            list = list.child(self.rule_view(index, cx));
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(page_header(
                "Layer Rules",
                "Layer surfaces by namespace: blur, dim, motion, order.",
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(format!(
                                "{} {}",
                                self.rows.len(),
                                if self.rows.len() == 1 {
                                    "ENTRY"
                                } else {
                                    "ENTRIES"
                                }
                            )),
                    )
                    .child(
                        ghost_button("lr-clear", t("CLEAR ALL"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.clear_all(cx))),
                    )
                    .child(
                        ghost_button("lr-add", t("+ Rule"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.add_rule(cx))),
                    ),
            )
            .child(save_revert_row(
                cx,
                |this, cx| this.save(cx),
                |this, cx| this.revert(cx),
            ))
            .child(notice_line(&self.notice, self.notice_error))
            .child(
                div()
                    .id("lr-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(list),
            )
            .into_any()
    }
}

#[cfg(test)]
mod picker_tests {
    use super::*;

    #[test]
    fn picker_shown_matches_key_or_label_case_insensitively() {
        let options = vec![
            ("float".to_string(), "Float".to_string()),
            ("noblur".to_string(), "No blur".to_string()),
            (
                "suppressevent".to_string(),
                "Ignore app request".to_string(),
            ),
        ];
        assert_eq!(picker_shown(&options, "").len(), 3);
        // label match ("Ignore app request")
        let shown = picker_shown(&options, "ignore");
        assert_eq!(
            shown,
            vec![(
                "suppressevent".to_string(),
                "Ignore app request".to_string()
            )]
        );
        // key match, case-insensitive
        let shown = picker_shown(&options, "NOBLUR");
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0, "noblur");
        // label-only fragment
        let shown = picker_shown(&options, "blur");
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0, "noblur");
        assert!(picker_shown(&options, "zzz").is_empty());
    }

    #[test]
    fn dedup_open_classes_unique_sorted_nonempty() {
        let frame = json!({
            "windows": [
                {"appId": "kitty"},
                {"appId": "firefox"},
                {"appId": "kitty"},
                {"appId": ""},
                {"title": "no app id"},
                {"appId": "code"},
            ]
        });
        assert_eq!(
            dedup_open_classes(&frame),
            vec![
                "code".to_string(),
                "firefox".to_string(),
                "kitty".to_string()
            ]
        );
        assert!(dedup_open_classes(&json!({})).is_empty());
        assert!(dedup_open_classes(&json!({"windows": []})).is_empty());
    }
    #[test]
    fn layer_prov_rows_filters_brackets_dead_and_caps() {
        let rows = vec![
            json!({"key": "wm.hyprland.layerRules", "ctl": "list", "caps": "layerRules"}),
            json!({"key": "wm.hyprland.layerRules[i].namespace", "ctl": "text"}),
            json!({"key": "niri.layerRules", "ctl": "list", "caps": "layerRules", "hostCaps": "niriHost"}),
            json!({"key": "other.layerRules", "ctl": "list"}),
            json!({"ctl": "list"}),
        ];
        let caps = json!({"layerRules": true});
        let host = json!({"niriHost": {"supported": true}});
        let shown = layer_prov_rows(&rows, &caps, &[], &host);
        let keys: Vec<&str> = shown
            .iter()
            .filter_map(|row| row.get("key").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![
                "wm.hyprland.layerRules",
                "niri.layerRules",
                "other.layerRules"
            ]
        );
        // dead key drops its row (modelsKey)
        let dead = vec!["wm.hyprland.layerRules".to_string()];
        let shown = layer_prov_rows(&rows, &caps, &dead, &host);
        assert_eq!(shown.len(), 2);
        // unsupported cap drops capped rows, host gate drops niri
        let shown = layer_prov_rows(&rows, &json!({}), &[], &json!({}));
        assert_eq!(shown.len(), 1);
        assert_eq!(
            shown[0].get("key").and_then(|v| v.as_str()),
            Some("other.layerRules")
        );
    }
}
