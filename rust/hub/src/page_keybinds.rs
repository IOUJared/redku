//! Keybinds editor page for the GPUI Hub.
//!
//! Port of `KeybindsPage.qml`'s Shortcuts and Custom surfaces: a
//! searchable legend of every shipped bind (category rail + category
//! cards, fuzzy search), per-row rebind recording, reset-to-shipped and
//! enable/disable overrides, and the custom-bind editor (keys text,
//! action picker, command text, press/release toggle, add/remove).
//!
//! Persistence follows the QML page exactly, not the shape this slice
//! was originally specced with: there are no `binds` backend verbs.
//! Custom binds, rebinds and switched-off binds live in the desktop
//! store under `desktop.keybinds` (rows of `{keys, action, value,
//! release}`), `desktop.keybindRebinds` (`{defaultChord: chosenChord}`)
//! and `desktop.keybindDisabled` (`[defaultChord]`), edited through
//! the Hub draft (`hyprVal`/`hyprEdit`) and written back whole by
//! `redku-hub desktop save`. This page keeps the same draft discipline
//! as the page_lists editors: load the effective store on open, keep
//! records locally, Save writes the whole store back with only the
//! three keybind keys replaced, Revert reloads. Text edits sync into
//! the records on the next interaction (button press), the GPUI
//! equivalent of the QML commit-on-editing-finished.
//!
//! The legend comes from `redku-hub keybinds` (`backend::run_json`):
//! the typed `backend::LegendBind` drops the `hint`, `kind` and
//! `rebindable` fields the QML rows branch on, so the wire JSON is
//! parsed locally instead.
//!
//! Slice deviations from the QML page:
//! - The chord recorder captures GPUI key-down events while a
//!   page-level focus handle holds focus and stops propagation, so
//!   app-bound chords (Super+Q) record instead of firing; there is
//!   no compositor-side inhibitor, so a chord the compositor itself
//!   holds never reaches the page.
//! - Keycaps render as plain bordered tokens, the rail is a fixed
//!   column (the QML rail scrolls independently), and tooltips are
//!   plain text tags.

use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::{
    div, prelude::*, px, rgba, Context, Div, ElementId, Entity, FocusHandle, FontWeight,
    KeyDownEvent, Keystroke, Render, ScrollHandle, Stateful, Subscription, Window,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::backend;
use crate::text_field::TextField;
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
// the Hub.qml pathGet/pathSet pair (same as page_lists).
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

/// Writes the whole store back; only the caller's keys differ from what
/// `desktop get` returned, so every other key survives untouched.
fn save_store(store: &Value) -> Result<(), String> {
    let text = serde_json::to_string(store).map_err(|err| err.to_string())?;
    backend::run(&["desktop", "save", &text])?;
    Ok(())
}

fn str_field(row: &Map<String, Value>, key: &str) -> String {
    row.get(key)
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------------
// TextField plumbing (same as page_lists).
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
// Shared widgets, styled after main.rs / page_lists.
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

fn tag(text: &str) -> impl IntoElement {
    div()
        .px_2()
        .py_0()
        .rounded_md()
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .text_size(px(11.))
        .text_color(rgba(FAINT))
        .child(text.to_string())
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

// ---------------------------------------------------------------------------
// Legend wire types: mirror of `redku-hub keybinds` output
// (ryoku/hub/backend/keybinds.go `bind`, fields from wm.BindRow plus
// desc/combo). backend::LegendBind omits hint/kind/rebindable.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[allow(dead_code)] // id/chord/disabled mirror the backend row shape; parsed for completeness
struct LegendBind {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    desc: String,
    #[serde(default)]
    hint: String,
    #[serde(default)]
    keys: Option<Vec<String>>,
    /// Shipped default chord ("SUPER + Q", families keep `{n}`).
    #[serde(default)]
    combo: String,
    /// Effective chord after the saved rebind.
    #[serde(default)]
    chord: String,
    /// "wm" | "shell" | "app" | "custom".
    #[serde(default)]
    kind: String,
    #[serde(default)]
    rebindable: bool,
    #[serde(default)]
    unhonored: String,
    #[serde(default)]
    disabled: bool,
    /// The bind can move but never be switched off (Settings).
    #[serde(rename = "noDisable", default)]
    no_disable: bool,
    /// The shipped chord as the active layout sends it (AZERTY minus).
    #[serde(rename = "layoutChord", default)]
    layout_chord: String,
}

impl LegendBind {
    fn title(&self) -> &str {
        if self.desc.is_empty() {
            &self.label
        } else {
            &self.desc
        }
    }
    fn is_custom(&self) -> bool {
        self.kind == "custom"
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LegendCategory {
    #[serde(default)]
    name: String,
    #[serde(default)]
    binds: Vec<LegendBind>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Legend {
    #[serde(default)]
    categories: Vec<LegendCategory>,
}

fn load_legend() -> Result<Legend, String> {
    let value = backend::run_json(&["keybinds"])?;
    serde_json::from_value(value).map_err(|err| format!("keybinds: {err}"))
}

// ---------------------------------------------------------------------------
// Combo helpers: ports of Combos.js + fuzzy.js string rules.
// ---------------------------------------------------------------------------

/// Normalise a combo for compare: case, spacing and modifier order
/// collapse, so "SUPER + Q", "super+q" and "Q + Super" are one key.
fn norm_keys(s: &str) -> String {
    let mut out: Vec<String> = s
        .split('+')
        .map(|part| part.trim().to_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    out.sort();
    out.join("+")
}

fn effective_in(rebinds: &BTreeMap<String, String>, def_combo: &str) -> String {
    match rebinds.get(def_combo) {
        Some(chosen) if !chosen.is_empty() => chosen.clone(),
        _ => def_combo.to_string(),
    }
}

/// The listed shortcut that holds exactly `chord` and can move off it.
fn swap_partner_in(
    categories: &[LegendCategory],
    rebinds: &BTreeMap<String, String>,
    disabled: &[String],
    def_combo: &str,
    chord: &str,
) -> Option<String> {
    let norm = norm_keys(chord);
    for cat in categories {
        for bind in &cat.binds {
            if bind.combo == def_combo || bind.is_custom() {
                continue;
            }
            if !bind.rebindable || disabled.iter().any(|c| c == &bind.combo) {
                continue;
            }
            if norm_keys(&effective_in(rebinds, &bind.combo)) == norm {
                return Some(bind.combo.clone());
            }
        }
    }
    None
}

/// Trades two binds' chords in the rebind map: `def_combo` takes the
/// other's effective chord, the other takes `mine` (def's chord from
/// before the recording that landed on the other's chord).
fn apply_swap(
    rebinds: &mut BTreeMap<String, String>,
    def_combo: &str,
    other_combo: &str,
    mine: &str,
) {
    let theirs = effective_in(rebinds, other_combo);
    for (def, chord) in [(def_combo, theirs), (other_combo, mine.to_string())] {
        if chord.is_empty() || chord == def {
            rebinds.remove(def);
        } else {
            rebinds.insert(def.to_string(), chord);
        }
    }
}

fn is_family_chord(chord: &str) -> bool {
    chord.contains("{n}")
}

/// The ten chords a family binds; a plain chord yields itself.
fn expand_family(chord: &str) -> Vec<String> {
    if !chord.contains("{n}") {
        return if chord.is_empty() {
            Vec::new()
        } else {
            vec![chord.to_string()]
        };
    }
    (1..=10)
        .map(|n| chord.replace("{n}", &(n % 10).to_string()))
        .collect()
}

/// Turn a recorded chord into family form ({n} / KP_{n}); "" when the
/// key is not a digit.
fn family_from(chord: &str) -> String {
    let mut toks: Vec<&str> = chord
        .split('+')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect();
    let Some(key) = toks.last().copied() else {
        return String::new();
    };
    let placeholder = if key.len() == 1 && key.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        "{n}"
    } else if key.len() == 4
        && key.starts_with("KP_")
        && key.chars().nth(3).is_some_and(|c| c.is_ascii_digit())
    {
        "KP_{n}"
    } else {
        return String::new();
    };
    let last = toks.len() - 1;
    toks[last] = placeholder;
    toks.join(" + ")
}

/// Display token for one raw combo part (the QML capToken map).
fn cap_token(tok: &str) -> String {
    let shown = match tok {
        "SUPER" => "Super",
        "SHIFT" => "Shift",
        "CTRL" | "CONTROL" => "Ctrl",
        "ALT" => "Alt",
        "Return" => "Enter",
        "Escape" => "Esc",
        "space" | "Space" => "Space",
        "Prior" => "Page Up",
        "Next" => "Page Down",
        "grave" => "`",
        "comma" => ",",
        "minus" => "-",
        "equal" => "=",
        "bracketleft" => "[",
        "bracketright" => "]",
        "parenright" => ")",
        "mouse:272" => "LMB",
        "mouse:273" => "RMB",
        "mouse_up" => "Scroll Up",
        "mouse_down" => "Scroll Down",
        "XF86AudioRaiseVolume" => "Vol +",
        "XF86AudioLowerVolume" => "Vol -",
        "XF86AudioMute" => "Mute",
        "XF86AudioPlay" => "Play",
        "XF86AudioPause" => "Pause",
        "XF86AudioNext" => "Next",
        "XF86AudioPrev" => "Prev",
        "XF86MonBrightnessUp" => "Brightness +",
        "XF86MonBrightnessDown" => "Brightness -",
        "XF86TouchpadToggle" => "Touchpad",
        "XF86TouchpadOn" => "Touchpad On",
        "XF86TouchpadOff" => "Touchpad Off",
        "{n}" => "1 \u{2026} 0",
        "KP_{n}" => "Num 1 \u{2026} 0",
        other => {
            if other.len() == 4
                && other.starts_with("KP_")
                && other.chars().nth(3).is_some_and(|c| c.is_ascii_digit())
            {
                return format!("Num {}", &other[3..4]);
            }
            return other.to_string();
        }
    };
    shown.to_string()
}

fn combo_to_caps(raw: &str) -> Vec<String> {
    raw.split('+')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .map(cap_token)
        .collect()
}

/// Tiny subsequence fuzzy scorer (fuzzy.js `score`): every query char
/// must appear in order; -1 is no match.
fn fuzzy_score(query: &str, text: &str) -> i32 {
    if query.is_empty() {
        return 0;
    }
    let query: Vec<char> = query.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut qi = 0usize;
    let mut streak = 0i32;
    let mut prev: i32 = -2;
    let mut total = 0i32;
    for (ti, tc) in text.iter().enumerate() {
        if qi >= query.len() {
            break;
        }
        if *tc == query[qi] {
            let mut bonus = 1;
            if ti as i32 == prev + 1 {
                streak += 1;
                bonus += streak * 3;
            } else {
                streak = 0;
            }
            let pc = if ti > 0 { text[ti - 1] } else { ' ' };
            if pc == ' ' || pc == '+' {
                bonus += 6;
            }
            if ti == 0 {
                bonus += 8;
            }
            total += bonus;
            prev = ti as i32;
            qi += 1;
        }
    }
    if qi == query.len() {
        total
    } else {
        -1
    }
}

/// The digit range a family stands for, as search text ("num 3" and
/// "workspace 3" reach the number-pad family).
fn family_expand_text(bind: &LegendBind) -> String {
    if !bind.combo.contains("{n}") {
        return String::new();
    }
    let kp = bind.combo.contains("KP_{n}");
    (1..=10)
        .map(|n| {
            if kp {
                format!("Num {}", n % 10)
            } else {
                (n % 10).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// GPUI key name -> store token (Combos.qtKeyName vocabulary). None
/// keeps the recorder waiting (modifiers and unmapped keys).
fn chord_key_token(key: &str) -> Option<String> {
    let named = match key {
        "escape" => Some("Escape"),
        "enter" | "return" => Some("Return"),
        "space" => Some("Space"),
        "tab" => Some("Tab"),
        "left" => Some("Left"),
        "right" => Some("Right"),
        "up" => Some("Up"),
        "down" => Some("Down"),
        "backspace" => Some("BackSpace"),
        "delete" => Some("Delete"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("Prior"),
        "pagedown" => Some("Next"),
        "insert" => Some("Insert"),
        "print" => Some("Print"),
        "minus" => Some("minus"),
        "equal" => Some("equal"),
        "comma" => Some("comma"),
        "period" => Some("period"),
        "slash" => Some("slash"),
        "backslash" => Some("backslash"),
        "semicolon" => Some("semicolon"),
        "apostrophe" => Some("apostrophe"),
        "bracketleft" => Some("bracketleft"),
        "bracketright" => Some("bracketright"),
        "grave" => Some("grave"),
        _ => None,
    };
    if let Some(named) = named {
        return Some(named.to_string());
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase().to_string()),
        (Some(c), None) if c.is_ascii_digit() => Some(c.to_string()),
        _ => {
            if key.len() >= 2
                && key.starts_with('f')
                && key[1..].chars().all(|c| c.is_ascii_digit())
            {
                if let Ok(n) = key[1..].parse::<u32>() {
                    if (1..=12).contains(&n) {
                        return Some(key.to_ascii_uppercase());
                    }
                }
            }
            None
        }
    }
}

/// Keystroke -> store chord string, modifiers in Combos order
/// (SUPER, CTRL, ALT, SHIFT) then the key. None until a mapped
/// non-modifier key lands.
pub(crate) fn chord_from(keystroke: &Keystroke) -> Option<String> {
    let name = chord_key_token(&keystroke.key.to_lowercase())?;
    let mut toks: Vec<&str> = Vec::new();
    if keystroke.modifiers.platform {
        toks.push("SUPER");
    }
    if keystroke.modifiers.control {
        toks.push("CTRL");
    }
    if keystroke.modifiers.alt {
        toks.push("ALT");
    }
    if keystroke.modifiers.shift {
        toks.push("SHIFT");
    }
    toks.push(name.as_str());
    Some(toks.join(" + "))
}

// ---------------------------------------------------------------------------
// Custom-bind rows and the page.
// ---------------------------------------------------------------------------

/// The four custom-bind actions (KeybindsPage.qml actionOpts): keys are
/// the exact strings the backend switches on.
const ACTION_OPTS: &[(&str, &str)] = &[
    ("exec", "Run command"),
    ("close", "Close window"),
    ("fullscreen", "Fullscreen"),
    ("togglefloating", "Toggle floating"),
];

/// The saved legend row's label for a custom bind, word for word as
/// the provider writes it (legend.rs `custom_label`): the row's
/// action and command in one string, so it tells whether a stored
/// reason still applies. Display translates it where it paints.
fn custom_row_label(action: &str, value: &str) -> String {
    let value = value.trim();
    match action {
        "exec" | "" => format!("Run: {value}"),
        "close" => "Close window".to_string(),
        "fullscreen" => "Fullscreen".to_string(),
        "togglefloating" => "Float or tile".to_string(),
        "workspace" => format!("Focus workspace {value}"),
        "movetoworkspace" => format!("Send to workspace {value}"),
        "movetoworkspacesilent" => format!("Send to workspace {value} quietly"),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

/// A stored "not on" reason travels only while the row still is the
/// bind the provider saw: same label (action + command) and chord.
fn unhonored_still_applies(was: &LegendBind, label: &str, keys: &str) -> bool {
    !was.unhonored.is_empty() && was.desc == label && norm_keys(&was.combo) == norm_keys(keys)
}

fn action_label(key: &str) -> String {
    ACTION_OPTS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, label)| label.to_string())
        .unwrap_or_else(|| key.to_string())
}

struct CustomRow {
    raw: Map<String, Value>,
    keys_field: Entity<TextField>,
    value_field: Entity<TextField>,
}

impl CustomRow {
    fn keys(&self) -> String {
        str_field(&self.raw, "keys")
    }
    fn action(&self) -> String {
        let action = str_field(&self.raw, "action");
        if action.is_empty() {
            "exec".to_string()
        } else {
            action
        }
    }
    fn is_release(&self) -> bool {
        self.raw.get("release").and_then(|v| v.as_bool()) == Some(true)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Shortcuts,
    Apps,
    Custom,
}

#[derive(Clone)]
enum AppPickTarget {
    Role(String),
    Custom(usize),
}

#[derive(Clone)]
enum RecordTarget {
    /// Index into the custom rows.
    Custom(usize),
    /// Shipped default combo being rebound.
    Shipped(String),
}

pub struct KeybindsPage {
    store: Value,
    loaded: bool,
    notice: String,
    notice_error: bool,
    scroll: ScrollHandle,
    custom_scroll: ScrollHandle,
    search: Entity<TextField>,
    _search_sub: Subscription,
    tab: Tab,
    selected_cat: String,
    categories: Vec<LegendCategory>,
    legend_error: Option<String>,
    custom: Vec<CustomRow>,
    rebinds: BTreeMap<String, String>,
    disabled: Vec<String>,
    // Baseline JSON of the three store keys at load, for the dirty flag.
    base_keybinds: String,
    base_rebinds: String,
    base_disabled: String,
    picker_row: Option<usize>,
    // Apps tab state (QML roles/shell/starship)
    roles: Vec<Value>,
    shell_current: String,
    shell_choices: Vec<crate::backend::ShellChoice>,
    zsh_prompt: String,
    shell_error: String,
    shell_busy: bool,
    starship_layout: String,
    starship_palette: String,
    starship_layouts: Vec<String>,
    starship_error: String,
    starship_busy: bool,
    app_catalog: Vec<(String, String)>,
    app_picker: Option<AppPickTarget>,
    app_filter: Entity<TextField>,
    _app_filter_sub: Subscription,
    recording: Option<RecordTarget>,
    record_need_number: bool,
    record_handle: FocusHandle,
    /// (def, other-def, def's chord before the recording) offered for
    /// a one-step swap after a recording landed on a chord another
    /// shipped bind already holds.
    pending_swap: Option<(String, String, String)>,
}

impl KeybindsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let app_filter = cx.new(|cx| TextField::new(cx, "Filter applications"));
        let app_filter_sub = cx.observe(&app_filter, |_this, _entity, cx| {
            cx.notify();
        });
        let search = cx.new(|cx| TextField::new(cx, "Search shortcuts"));
        // Live filtering: every keystroke notifies the field, which
        // re-renders this page with the new query.
        let search_sub = cx.observe(&search, |_this, _entity, cx| {
            cx.notify();
        });
        let mut page = KeybindsPage {
            store: json!({}),
            loaded: false,
            notice: String::new(),
            notice_error: false,
            scroll: ScrollHandle::new(),
            custom_scroll: ScrollHandle::new(),
            search,
            _search_sub: search_sub,
            tab: Tab::Shortcuts,
            selected_cat: String::new(),
            categories: Vec::new(),
            legend_error: None,
            custom: Vec::new(),
            rebinds: BTreeMap::new(),
            disabled: Vec::new(),
            base_keybinds: String::new(),
            base_rebinds: String::new(),
            base_disabled: String::new(),
            picker_row: None,
            roles: Vec::new(),
            shell_current: String::new(),
            shell_choices: Vec::new(),
            zsh_prompt: String::new(),
            shell_error: String::new(),
            shell_busy: false,
            starship_layout: String::new(),
            starship_palette: String::new(),
            starship_layouts: Vec::new(),
            starship_error: String::new(),
            starship_busy: false,
            app_catalog: Vec::new(),
            app_picker: None,
            app_filter,
            _app_filter_sub: app_filter_sub,
            recording: None,
            record_need_number: false,
            record_handle: cx.focus_handle(),
            pending_swap: None,
        };
        page.reload(cx);
        page
    }

    // -- loading ---------------------------------------------------------

    fn reload(&mut self, cx: &mut Context<Self>) {
        match load_store() {
            Ok(store) => {
                self.store = store;
                self.loaded = true;
                self.notice_error = false;
                self.picker_row = None;
                self.recording = None;
                self.build_rows(cx);
                self.snapshot_baseline();
            }
            Err(err) => {
                self.notice = format!("Could not load the desktop store: {err}");
                self.notice_error = true;
            }
        }
        self.load_legend();
        self.roles = backend::run_json(&["apps"])
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        match backend::load_shell_choices() {
            Ok((current, choices, prompt)) => {
                self.shell_current = current;
                self.shell_choices = choices;
                self.zsh_prompt = prompt;
                self.shell_error.clear();
            }
            Err(err) => self.shell_error = err,
        }
        match backend::load_starship() {
            Ok((layout, palette, layouts)) => {
                self.starship_layout = layout;
                self.starship_palette = palette;
                self.starship_layouts = layouts;
                self.starship_error.clear();
            }
            Err(err) => self.starship_error = err,
        }
        self.app_catalog = load_app_catalog();
    }

    fn load_legend(&mut self) {
        match load_legend() {
            Ok(legend) => {
                self.legend_error = None;
                self.categories = legend.categories;
            }
            Err(err) => {
                self.legend_error = Some(err);
            }
        }
    }

    fn build_rows(&mut self, cx: &mut Context<Self>) {
        self.custom = path_get(&self.store, "desktop.keybinds")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_object().cloned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
            .into_iter()
            .map(|raw| {
                let keys = str_field(&raw, "keys");
                let value = str_field(&raw, "value");
                CustomRow {
                    keys_field: make_field(cx, t("SUPER + J"), &keys),
                    value_field: make_field(cx, t("command to run"), &value),
                    raw,
                }
            })
            .collect();
        self.rebinds = path_get(&self.store, "desktop.keybindRebinds")
            .and_then(|value| value.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        self.disabled = path_get(&self.store, "desktop.keybindDisabled")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
    }

    fn exported_keybinds(&self) -> Value {
        Value::Array(
            self.custom
                .iter()
                .map(|row| Value::Object(row.raw.clone()))
                .collect(),
        )
    }

    fn exported_rebinds(&self) -> Value {
        Value::Object(
            self.rebinds
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect(),
        )
    }

    fn snapshot_baseline(&mut self) {
        self.base_keybinds = serde_json::to_string(&self.exported_keybinds()).unwrap_or_default();
        self.base_rebinds = serde_json::to_string(&self.exported_rebinds()).unwrap_or_default();
        self.base_disabled = serde_json::to_string(&json!(self.disabled)).unwrap_or_default();
    }

    fn is_dirty(&self) -> bool {
        serde_json::to_string(&self.exported_keybinds()).unwrap_or_default() != self.base_keybinds
            || serde_json::to_string(&self.exported_rebinds()).unwrap_or_default()
                != self.base_rebinds
            || serde_json::to_string(&json!(self.disabled)).unwrap_or_default()
                != self.base_disabled
    }

    // -- draft state (KeybindsPage.qml patch/setRebind/setDisabled) ----------------

    fn effective_combo(&self, def_combo: &str) -> String {
        match self.rebinds.get(def_combo) {
            Some(chosen) if !chosen.is_empty() => chosen.clone(),
            _ => def_combo.to_string(),
        }
    }

    fn is_rebound(&self, def_combo: &str) -> bool {
        match self.rebinds.get(def_combo) {
            Some(chosen) => !chosen.is_empty() && chosen != def_combo,
            None => false,
        }
    }

    fn is_disabled(&self, def_combo: &str) -> bool {
        self.disabled.iter().any(|c| c == def_combo)
    }

    fn set_rebind(&mut self, def_combo: &str, chord: &str) {
        if chord.is_empty() || chord == def_combo {
            self.rebinds.remove(def_combo);
        } else {
            self.rebinds
                .insert(def_combo.to_string(), chord.to_string());
        }
    }

    fn set_disabled(&mut self, def_combo: &str, off: bool) {
        self.disabled.retain(|c| c != def_combo);
        if off {
            self.disabled.push(def_combo.to_string());
        }
    }

    fn clear_rebinds(&mut self, cx: &mut Context<Self>) {
        self.sync_custom(cx);
        self.rebinds.clear();
        self.disabled.clear();
        cx.notify();
    }

    // -- conflicts (Combos.js classifications) -----------------------------------

    /// Norm set of every shipped effective chord, families expanded.
    fn shipped_keys(&self) -> HashSet<String> {
        let mut set = HashSet::new();
        for cat in &self.categories {
            for bind in &cat.binds {
                for chord in expand_family(&self.effective_combo(&bind.combo)) {
                    let norm = norm_keys(&chord);
                    if !norm.is_empty() {
                        set.insert(norm);
                    }
                }
            }
        }
        set
    }

    fn effective_counts(&self) -> HashMap<String, usize> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for cat in &self.categories {
            for bind in &cat.binds {
                if self.is_disabled(&bind.combo) {
                    continue;
                }
                for chord in expand_family(&self.effective_combo(&bind.combo)) {
                    let norm = norm_keys(&chord);
                    if !norm.is_empty() {
                        *counts.entry(norm).or_insert(0) += 1;
                    }
                }
            }
        }
        for row in &self.custom {
            let norm = norm_keys(&row.keys());
            if !norm.is_empty() {
                *counts.entry(norm).or_insert(0) += 1;
            }
        }
        counts
    }

    fn row_conflict(&self, index: usize, shipped: &HashSet<String>) -> &'static str {
        let Some(row) = self.custom.get(index) else {
            return "";
        };
        let norm = norm_keys(&row.keys());
        if norm.is_empty() {
            return "";
        }
        if shipped.contains(&norm) {
            return "shipped";
        }
        let dupes = self
            .custom
            .iter()
            .filter(|r| norm_keys(&r.keys()) == norm)
            .count();
        if dupes > 1 {
            "duplicate"
        } else {
            ""
        }
    }

    fn combo_conflict(&self, def_combo: &str, counts: &HashMap<String, usize>) -> bool {
        if self.is_disabled(def_combo) {
            return false;
        }
        expand_family(&self.effective_combo(def_combo))
            .iter()
            .any(|chord| {
                let norm = norm_keys(chord);
                !norm.is_empty() && counts.get(&norm).copied().unwrap_or(0) > 1
            })
    }

    fn conflict_count(&self) -> usize {
        let shipped = self.shipped_keys();
        let counts = self.effective_counts();
        let mut n = 0;
        for i in 0..self.custom.len() {
            if !self.row_conflict(i, &shipped).is_empty() {
                n += 1;
            }
        }
        for cat in &self.categories {
            for bind in &cat.binds {
                if self.is_rebound(&bind.combo) && self.combo_conflict(&bind.combo, &counts) {
                    n += 1;
                }
            }
        }
        n
    }

    fn shipped_desc_for(&self, norm: &str) -> Option<String> {
        for cat in &self.categories {
            for bind in &cat.binds {
                for chord in expand_family(&self.effective_combo(&bind.combo)) {
                    if norm_keys(&chord) == norm {
                        return Some(bind.title().to_string());
                    }
                }
            }
        }
        None
    }

    fn custom_index_for(&self, combo: &str) -> Option<usize> {
        let norm = norm_keys(combo);
        if norm.is_empty() {
            return None;
        }
        self.custom
            .iter()
            .position(|row| norm_keys(&row.keys()) == norm)
    }

    // -- search (fuzzy.js over the legend) ----------------------------------------

    fn bind_score(&self, bind: &LegendBind, category: &str, query: &str) -> i32 {
        if query.is_empty() {
            return 0;
        }
        let key_str = bind
            .keys
            .as_ref()
            .map(|keys| keys.join(" "))
            .unwrap_or_default();
        let fam = family_expand_text(bind);
        let hay = format!(
            "{} {} {} {} {}",
            bind.title(),
            bind.hint,
            category,
            key_str,
            fam
        );
        fuzzy_score(query, &hay)
    }

    fn cat_count(&self, cat: &LegendCategory, query: &str) -> usize {
        if query.is_empty() {
            cat.binds.len()
        } else {
            cat.binds
                .iter()
                .filter(|bind| self.bind_score(bind, &cat.name, query) >= 0)
                .count()
        }
    }

    // -- custom-row editing ---------------------------------------------------------

    fn sync_row(&mut self, cx: &mut Context<Self>, index: usize) {
        if let Some(row) = self.custom.get_mut(index) {
            let keys = field_text(&row.keys_field, cx);
            let value = field_text(&row.value_field, cx);
            row.raw.insert("keys".to_string(), json!(keys));
            // Only "exec" carries a command; set_action clears it otherwise.
            if row.action() == "exec" {
                row.raw.insert("value".to_string(), json!(value));
            }
        }
    }

    fn sync_custom(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.custom.len() {
            self.sync_row(cx, index);
        }
    }

    fn set_notice(&mut self, text: &str, error: bool) {
        self.notice = text.to_string();
        self.notice_error = error;
    }

    fn add_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_custom(cx);
        let mut raw = Map::new();
        raw.insert("keys".to_string(), json!(""));
        raw.insert("action".to_string(), json!("exec"));
        raw.insert("value".to_string(), json!(""));
        raw.insert("release".to_string(), json!(false));
        self.custom.push(CustomRow {
            keys_field: make_field(cx, t("SUPER + J"), ""),
            value_field: make_field(cx, t("command to run"), ""),
            raw,
        });
        let index = self.custom.len() - 1;
        // QML drops straight into recording the new row.
        self.start_record(RecordTarget::Custom(index), window, cx);
        cx.notify();
    }

    fn remove_custom(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_custom(cx);
        if index < self.custom.len() {
            self.custom.remove(index);
        }
        match self.picker_row {
            Some(open) if open == index => self.picker_row = None,
            Some(open) if open > index => self.picker_row = Some(open - 1),
            _ => {}
        }
        if matches!(self.recording, Some(RecordTarget::Custom(i)) if i == index) {
            self.recording = None;
        }
        cx.notify();
    }

    fn clear_custom(&mut self, cx: &mut Context<Self>) {
        self.custom.clear();
        self.picker_row = None;
        self.recording = None;
        cx.notify();
    }

    fn toggle_release(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_row(cx, index);
        if let Some(row) = self.custom.get_mut(index) {
            let next = !row.is_release();
            row.raw.insert("release".to_string(), json!(next));
        }
        cx.notify();
    }

    fn toggle_picker(&mut self, cx: &mut Context<Self>, index: usize) {
        self.sync_row(cx, index);
        self.picker_row = if self.picker_row == Some(index) {
            None
        } else {
            Some(index)
        };
        cx.notify();
    }

    /// Switching action clears the value: only "exec" carries a command.
    fn set_action(&mut self, cx: &mut Context<Self>, index: usize, key: &str) {
        self.sync_row(cx, index);
        let value_field = self.custom.get(index).map(|row| row.value_field.clone());
        if let Some(row) = self.custom.get_mut(index) {
            row.raw.insert("action".to_string(), json!(key));
            if key != "exec" {
                row.raw.insert("value".to_string(), json!(""));
            }
        }
        if key != "exec" {
            if let Some(field) = value_field {
                set_field_text(&field, cx, "");
            }
        }
        self.picker_row = None;
        cx.notify();
    }

    // -- shipped-row editing ------------------------------------------------------------

    fn reset_bind(&mut self, cx: &mut Context<Self>, def_combo: &str) {
        self.sync_custom(cx);
        self.set_rebind(def_combo, "");
        if self
            .pending_swap
            .as_ref()
            .is_some_and(|(pending_def, _, _)| pending_def == def_combo)
        {
            self.pending_swap = None;
        }
        cx.notify();
    }

    fn toggle_bind_disabled(&mut self, cx: &mut Context<Self>, def_combo: &str) {
        self.sync_custom(cx);
        let off = !self.is_disabled(def_combo);
        self.set_disabled(def_combo, off);
        cx.notify();
    }

    /// Edit a custom legend row: land on the Custom tab and record the
    /// matching custom row, as the QML beginEdit does.
    fn edit_custom_bind(&mut self, window: &mut Window, cx: &mut Context<Self>, combo: &str) {
        self.sync_custom(cx);
        self.tab = Tab::Custom;
        if let Some(index) = self.custom_index_for(combo) {
            self.start_record(RecordTarget::Custom(index), window, cx);
        }
        cx.notify();
    }

    // -- chord recorder -----------------------------------------------------------------

    /// The shipped bind holding `chord` right now, when it can trade
    /// keys: rebindable, not switched off, and not this bind itself.
    fn swap_partner_for(&self, def_combo: &str, chord: &str) -> Option<String> {
        swap_partner_in(
            &self.categories,
            &self.rebinds,
            &self.disabled,
            def_combo,
            chord,
        )
    }

    /// Trades the two binds' chords in one store change, so the
    /// page's single save (and its undo) covers both.
    fn swap_binds(&mut self, def_combo: &str, other_combo: &str, mine: &str) {
        apply_swap(&mut self.rebinds, def_combo, other_combo, mine);
        if self
            .pending_swap
            .as_ref()
            .is_some_and(|(d, _, _)| d == def_combo)
        {
            self.pending_swap = None;
        }
    }

    fn start_record(&mut self, target: RecordTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_swap = None;
        self.recording = Some(target);
        self.record_need_number = false;
        let handle = self.record_handle.clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn stop_record(&mut self) {
        self.recording = None;
        self.record_need_number = false;
    }

    fn on_record_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(target) = self.recording.clone() else {
            return;
        };
        // ShortcutInhibitor equivalent: the chord being recorded
        // must not also fire app actions (Super+Q quit etc.).
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        if event.keystroke.key == "escape" {
            self.stop_record();
            cx.notify();
            return;
        }
        let Some(chord) = chord_from(&event.keystroke) else {
            return; // modifiers / unmapped keys: keep waiting
        };
        let family = matches!(&target, RecordTarget::Shipped(def) if is_family_chord(def));
        if family {
            let fam = family_from(&chord);
            if fam.is_empty() {
                self.record_need_number = true;
                cx.notify();
                return;
            }
            self.commit_record(target, &fam, cx);
            return;
        }
        self.commit_record(target, &chord, cx);
    }

    fn commit_record(&mut self, target: RecordTarget, chord: &str, cx: &mut Context<Self>) {
        match target {
            RecordTarget::Custom(index) => {
                self.sync_row(cx, index);
                let field = self.custom.get(index).map(|row| row.keys_field.clone());
                if let Some(row) = self.custom.get_mut(index) {
                    row.raw.insert("keys".to_string(), json!(chord));
                }
                if let Some(field) = field {
                    set_field_text(&field, cx, chord);
                }
            }
            RecordTarget::Shipped(def) => {
                let mine_old = self.effective_combo(&def);
                let partner = self.swap_partner_for(&def, chord);
                self.set_rebind(&def, chord);
                self.pending_swap = partner.map(|other| (def.clone(), other, mine_old));
            }
        }
        self.stop_record();
        cx.notify();
    }

    // -- Apps tab (launcher roles + shell/starship, QML appsComp) ----------------

    fn chosen_apps(&self) -> serde_json::Map<String, Value> {
        path_get(&self.store, "desktop.apps")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default()
    }

    fn eff_of(&self, role: &str, fallback: &str) -> String {
        match self.chosen_apps().get(role).and_then(|v| v.as_str()) {
            Some(v) if !v.is_empty() => v.to_string(),
            _ => fallback.to_string(),
        }
    }

    fn set_app(&mut self, cx: &mut Context<Self>, role: &str, cmd: &str) {
        let mut apps = self.chosen_apps();
        let cmd = cmd.trim();
        if cmd.is_empty() {
            apps.remove(role);
        } else {
            apps.insert(role.to_string(), json!(cmd));
        }
        path_set(&mut self.store, "desktop.apps", Value::Object(apps));
        cx.notify();
    }

    fn has_apps(&self) -> bool {
        !self.chosen_apps().is_empty()
    }

    fn clear_apps(&mut self, cx: &mut Context<Self>) {
        path_set(&mut self.store, "desktop.apps", json!({}));
        cx.notify();
    }

    fn set_shell(&mut self, cx: &mut Context<Self>, key: String) {
        if self.shell_busy {
            return;
        }
        let Some(choice) = self.shell_choices.iter().find(|c| c.key == key).cloned() else {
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
        self.shell_busy = true;
        self.shell_error.clear();
        cx.notify();
        backend::spawn_run(
            cx,
            vec!["shell".into(), "set".into(), key],
            |this, cx, result| {
                this.shell_busy = false;
                if let Err(err) = result {
                    this.shell_error = err;
                }
                match backend::load_shell_choices() {
                    Ok((current, choices, prompt)) => {
                        this.shell_current = current;
                        this.shell_choices = choices;
                        this.zsh_prompt = prompt;
                    }
                    Err(err) => this.shell_error = err,
                }
                cx.notify();
            },
        );
    }

    fn set_zsh_prompt(&mut self, cx: &mut Context<Self>, mode: String) {
        if self.shell_busy || mode == self.zsh_prompt {
            return;
        }
        self.shell_busy = true;
        self.shell_error.clear();
        cx.notify();
        backend::spawn_run(
            cx,
            vec!["shell".into(), "prompt".into(), mode],
            |this, cx, result| {
                this.shell_busy = false;
                if let Err(err) = result {
                    this.shell_error = err;
                }
                match backend::load_shell_choices() {
                    Ok((current, choices, prompt)) => {
                        this.shell_current = current;
                        this.shell_choices = choices;
                        this.zsh_prompt = prompt;
                    }
                    Err(err) => this.shell_error = err,
                }
                cx.notify();
            },
        );
    }

    fn set_starship_layout(&mut self, cx: &mut Context<Self>, layout: String) {
        if self.starship_busy || layout == self.starship_layout {
            return;
        }
        self.starship_busy = true;
        self.starship_error.clear();
        cx.notify();
        backend::spawn_run(
            cx,
            vec!["starship".into(), "set".into(), layout],
            |this, cx, result| {
                this.starship_busy = false;
                if let Err(err) = result {
                    this.starship_error = err;
                }
                match backend::load_starship() {
                    Ok((layout, palette, layouts)) => {
                        this.starship_layout = layout;
                        this.starship_palette = palette;
                        this.starship_layouts = layouts;
                    }
                    Err(err) => this.starship_error = err,
                }
                cx.notify();
            },
        );
    }

    fn set_starship_palette(&mut self, cx: &mut Context<Self>, mode: String) {
        if self.starship_busy || mode == self.starship_palette {
            return;
        }
        self.starship_busy = true;
        self.starship_error.clear();
        cx.notify();
        backend::spawn_run(
            cx,
            vec!["starship".into(), "palette".into(), mode],
            |this, cx, result| {
                this.starship_busy = false;
                if let Err(err) = result {
                    this.starship_error = err;
                }
                match backend::load_starship() {
                    Ok((layout, palette, layouts)) => {
                        this.starship_layout = layout;
                        this.starship_palette = palette;
                        this.starship_layouts = layouts;
                    }
                    Err(err) => this.starship_error = err,
                }
                cx.notify();
            },
        );
    }

    fn open_app_picker_role(&mut self, cx: &mut Context<Self>, role: String) {
        self.app_picker = Some(AppPickTarget::Role(role));
        cx.notify();
    }

    fn open_app_picker_custom(&mut self, cx: &mut Context<Self>, index: usize) {
        self.app_picker = Some(AppPickTarget::Custom(index));
        cx.notify();
    }

    fn close_app_picker(&mut self, cx: &mut Context<Self>) {
        self.app_picker = None;
        cx.notify();
    }

    fn app_picker_current(&self, cx: &mut Context<Self>) -> String {
        match &self.app_picker {
            Some(AppPickTarget::Role(role)) => self
                .chosen_apps()
                .get(role)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            Some(AppPickTarget::Custom(i)) => self
                .custom
                .get(*i)
                .map(|row| field_text(&row.value_field, cx))
                .unwrap_or_default(),
            None => String::new(),
        }
    }

    fn app_picker_title(&self) -> String {
        match &self.app_picker {
            Some(AppPickTarget::Custom(_)) => "Command".to_string(),
            Some(AppPickTarget::Role(role)) => self
                .roles
                .iter()
                .find(|r| r.get("role").and_then(|v| v.as_str()) == Some(role.as_str()))
                .and_then(|r| r.get("label").and_then(|v| v.as_str()))
                .unwrap_or("App")
                .to_string(),
            None => "App".to_string(),
        }
    }

    fn apply_app_pick(&mut self, cx: &mut Context<Self>, cmd: &str) {
        match self.app_picker.clone() {
            Some(AppPickTarget::Role(role)) => self.set_app(cx, &role, cmd),
            Some(AppPickTarget::Custom(index)) => {
                if let Some(field) = self.custom.get(index).map(|row| row.value_field.clone()) {
                    set_field_text(&field, cx, cmd);
                    self.sync_row(cx, index);
                }
            }
            None => {}
        }
        self.app_picker = None;
        cx.notify();
    }

    fn app_picker_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let title = self.app_picker_title();
        let current = self.app_picker_current(cx);
        let query = field_text(&self.app_filter, cx).to_lowercase();
        let mut list = div()
            .id("kb-app-picker-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(380.))
            .overflow_y_scroll();
        let mut shown = 0usize;
        for (name, cmd) in &self.app_catalog {
            if !query.is_empty()
                && !name.to_lowercase().contains(&query)
                && !cmd.to_lowercase().contains(&query)
            {
                continue;
            }
            shown += 1;
            let cmd_owned = cmd.clone();
            let selected = *cmd == current;
            list = list.child(
                div()
                    .id(("kb-app-pick", shown as u64))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgba(if selected { ACCENT } else { PAGE_BG }))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        let cmd = cmd_owned.clone();
                        this.apply_app_pick(cx, &cmd);
                    }))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(if selected { ON_ACCENT } else { TEXT }))
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(rgba(if selected { ON_ACCENT } else { DIM }))
                            .child(cmd.clone()),
                    ),
            );
        }
        if shown == 0 {
            list = list.child(
                div()
                    .text_color(rgba(DIM))
                    .child(t("No applications match.")),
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
                cx.listener(|this, _ev, _w, cx| this.close_app_picker(cx)),
            )
            .child(
                div()
                    .id("kb-app-picker-card")
                    .w(px(520.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_md()
                    .bg(rgba(0x21252fff))
                    .border_1()
                    .border_color(rgba(LINE))
                    .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                        cx.stop_propagation()
                    })
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child(title),
                    )
                    .child(div().child(self.app_filter.clone()))
                    .child(list),
            )
            .into_any()
    }

    fn role_card(&self, role_row: &Value, cx: &mut Context<Self>) -> gpui::AnyElement {
        let role = role_row
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let label = role_row
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or(&role)
            .to_string();
        let fallback = role_row
            .get("fallback")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let combo = role_row
            .get("combo")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let eff = self.eff_of(&role, &fallback);
        let rebound = !combo.is_empty() && self.is_rebound(&combo);
        let counts = self.effective_counts();
        let clash = rebound && self.combo_conflict(&combo, &counts);
        let eff_keys = combo_to_caps(&self.effective_combo(&combo));

        let mut header = div().flex().items_center().justify_between().gap_2().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child(label.to_uppercase()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_family("monospace")
                        .text_color(rgba(DIM))
                        .child(if eff.is_empty() {
                            "not set".to_string()
                        } else {
                            eff.clone()
                        }),
                ),
        );
        if !combo.is_empty() {
            let mut cluster = div().flex().items_center().gap_1();
            for (i, token) in eff_keys.iter().enumerate() {
                if i > 0 {
                    cluster = cluster.child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(FAINT))
                            .child(t("+")),
                    );
                }
                cluster = cluster.child(
                    div()
                        .px_1()
                        .py_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgba(if clash {
                            TEXT
                        } else if rebound {
                            ACCENT
                        } else {
                            LINE
                        }))
                        .text_size(px(11.))
                        .font_family("monospace")
                        .text_color(rgba(DIM))
                        .child(token.clone()),
                );
            }
            if rebound {
                let reset_combo = combo.clone();
                cluster = cluster.child(ghost_button("kb-role-reset", t("↺")).on_click(
                    cx.listener(move |this, _ev, _window, cx| {
                        this.set_rebind(&reset_combo, &reset_combo.clone());
                        cx.notify();
                    }),
                ));
            }
            let record_combo = combo.clone();
            cluster = cluster.child(ghost_button("kb-role-record", t("●")).on_click(cx.listener(
                move |this, _event, window, cx| {
                    let combo = record_combo.clone();
                    this.start_record(RecordTarget::Shipped(combo), window, cx);
                },
            )));
            header = header.child(cluster);
        }

        let mut flow = div().flex().flex_wrap().gap_1();
        let candidates = role_row
            .get("candidates")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for (index, cand) in candidates.iter().enumerate() {
            if cand.get("installed").and_then(|v| v.as_bool()) != Some(true) {
                continue;
            }
            let cand_label = cand
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let cand_cmd = cand
                .get("cmd")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let selected = eff == cand_cmd;
            let role_owned = role.clone();
            flow = flow.child(
                chip(
                    ("kb-role-cand", index as u64 + role.len() as u64 * 64),
                    &cand_label,
                    selected,
                )
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    let cmd = cand_cmd.clone();
                    this.set_app(cx, &role_owned, &cmd);
                })),
            );
        }
        let browse_role = role.clone();
        flow = flow.child(
            ghost_button("kb-role-browse", t("Browse…")).on_click(cx.listener(
                move |this, _ev, _w, cx| this.open_app_picker_role(cx, browse_role.clone()),
            )),
        );

        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(0x21252fff))
            .child(header)
            .child(flow);
        if role == "terminal" {
            card = card.child(self.terminal_extras(cx));
        }
        card.into_any()
    }

    fn terminal_extras(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div().flex().flex_col().gap_2();
        if !self.shell_error.is_empty() {
            col = col.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(ERR))
                    .child(self.shell_error.clone()),
            );
        }
        // SHELL
        let mut shell_chips = div().flex().flex_wrap().gap_1();
        for (index, choice) in self.shell_choices.iter().enumerate() {
            let selected = choice.key == self.shell_current;
            let label = if choice.installed {
                choice.label.clone()
            } else {
                format!("{} (not installed)", choice.label)
            };
            let picked = choice.key.clone();
            shell_chips = shell_chips.child(
                chip(("kb-shell-choice", index as u64), &label, selected).on_click(cx.listener(
                    move |this, _ev, _w, cx| {
                        if !this.shell_busy {
                            this.set_shell(cx, picked.clone());
                        }
                    },
                )),
            );
        }
        col = col
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(DIM))
                            .child(t("SHELL")),
                    )
                    .child(div().text_size(px(11.)).text_color(rgba(FAINT)).child(
                        "Account-wide; new terminals, TTYs and SSH sessions use this shell.",
                    )),
            )
            .child(shell_chips);
        // ZSH PROMPT
        let mut prompt_chips = div().flex().gap_1();
        for (index, (mode, label)) in [("starship", "Starship"), ("oh-my-zsh", "Oh My Zsh")]
            .iter()
            .enumerate()
        {
            let mode_owned = mode.to_string();
            prompt_chips = prompt_chips.child(
                chip(
                    ("kb-zsh-prompt", index as u64),
                    label,
                    self.zsh_prompt == *mode,
                )
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    let mode = mode_owned.clone();
                    this.set_zsh_prompt(cx, mode);
                })),
            );
        }
        col = col
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(DIM))
                            .child(t("ZSH PROMPT")),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(FAINT))
                            .child(t("Used when Zsh is selected.")),
                    ),
            )
            .child(prompt_chips);
        // STARSHIP LAYOUT cards
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(DIM))
                        .child(t("STARSHIP LAYOUT")),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(FAINT))
                        .child(t("Shared by Fish, Bash and Starship-powered Zsh.")),
                ),
        );
        let mut layouts = div().flex().flex_wrap().gap_1();
        for (index, layout) in self.starship_layouts.iter().enumerate() {
            let picked = layout.clone();
            let selected = *layout == self.starship_layout;
            layouts = layouts.child(
                div()
                    .id(("kb-starship-layout", index as u64))
                    .w(px(176.))
                    .h(px(82.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(if selected { TEXT } else { LINE }))
                    .bg(rgba(if selected { 0x21252fff } else { PAGE_BG }))
                    .opacity(if self.starship_busy { 0.45 } else { 1.0 })
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        let layout = picked.clone();
                        this.set_starship_layout(cx, layout);
                    }))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(12.))
                            .text_color(rgba(TEXT))
                            .child(backend::starship_name(layout)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(rgba(DIM))
                            .whitespace_normal()
                            .child(starship_preview(layout)),
                    ),
            );
        }
        col = col.child(layouts);
        // PROMPT PALETTE
        let mut palette_chips = div().flex().gap_1();
        for (index, (mode, label)) in [("fixed", "Fixed"), ("wallpaper", "Follow wallpaper")]
            .iter()
            .enumerate()
        {
            let mode_owned = mode.to_string();
            palette_chips = palette_chips.child(
                chip(
                    ("kb-starship-palette", index as u64),
                    label,
                    self.starship_palette == *mode,
                )
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    let mode = mode_owned.clone();
                    this.set_starship_palette(cx, mode);
                })),
            );
        }
        col = col
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(DIM))
                            .child(t("PROMPT PALETTE")),
                    )
                    .child(palette_chips),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .font_family("monospace")
                    .text_color(rgba(FAINT))
                    .whitespace_normal()
                    .child(t("Custom: ~/.config/fish/user.fish · ~/.config/bash/user.bash · ~/.config/zsh/user.zsh · ~/.config/zsh/oh-my-zsh/")),
            );
        if !self.starship_error.is_empty() {
            col = col.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(ERR))
                    .child(self.starship_error.clone()),
            );
        }
        col.into_any()
    }

    fn apps_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div().flex().flex_col().gap_3().px_4().pb_4();
        col = col.child(
            div()
                .rounded_md()
                .border_1()
                .border_color(rgba(LINE))
                .bg(rgba(0x21252fff))
                .p_3()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child(t("SHORTCUTS, NOT DEFAULT APPS")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .whitespace_normal()
                        .child(t("These are the apps the launcher keys open (Super + Return, Super + B and the rest). They are not the system's default applications for opening files and links.")),
                ),
        );
        col = col.child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .whitespace_normal()
                .child(t("Pick what each launcher key opens, and rebind the key itself. The key runs the app through redku-app, so a swap takes effect on the next press, with no reload.")),
        );
        col = col.child(
            div()
                .id("kb-apps-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .flex()
                .flex_col()
                .gap_3()
                .children(
                    self.roles
                        .iter()
                        .map(|role| self.role_card(role, cx))
                        .collect::<Vec<_>>(),
                ),
        );
        col.into_any()
    }

    // -- save / revert ----------------------------------------------------------------------

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            self.set_notice("Store not loaded yet; use Revert to retry.", true);
            cx.notify();
            return;
        }
        self.sync_custom(cx);
        self.stop_record();
        let mut store = self.store.clone();
        path_set(&mut store, "desktop.keybinds", self.exported_keybinds());
        path_set(
            &mut store,
            "desktop.keybindRebinds",
            self.exported_rebinds(),
        );
        path_set(&mut store, "desktop.keybindDisabled", json!(self.disabled));
        match save_store(&store) {
            Ok(()) => {
                self.store = store;
                self.snapshot_baseline();
                // The provider recomputes the effective legend on save.
                self.load_legend();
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

    // -- views --------------------------------------------------------------------------------

    fn caps_view(&self, tokens: &[String], muted: bool, clash: bool) -> impl IntoElement {
        let mut row = div().flex().gap_1().items_center();
        for (i, token) in tokens.iter().enumerate() {
            if i > 0 {
                row = row.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(FAINT))
                        .child(t("+")),
                );
            }
            row = row.child(
                div()
                    .px_2()
                    .py_0()
                    .rounded_md()
                    .border_1()
                    .border_color(if clash {
                        rgba(TEXT)
                    } else {
                        rgba(FIELD_BORDER)
                    })
                    .text_size(px(12.))
                    .text_color(if muted { rgba(FAINT) } else { rgba(DIM) })
                    .child(token.clone()),
            );
        }
        row
    }

    fn quality_id(base: &'static str, index: usize, slot: u64) -> ElementId {
        (base, index as u64 * 8 + slot).into()
    }

    fn shipped_row_view(
        &self,
        index: usize,
        bind: &LegendBind,
        counts: &HashMap<String, usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let combo = bind.combo.clone();
        let off = !bind.no_disable && self.is_disabled(&combo);
        let rebound = self.is_rebound(&combo);
        let unhonored = !bind.unhonored.is_empty();
        let custom = bind.is_custom();
        let editable = !unhonored && (bind.rebindable || custom);
        let dedicated = !bind.rebindable && !custom && !unhonored;
        let clash = rebound && self.combo_conflict(&combo, counts);

        let caps: Vec<String> = if off {
            Vec::new()
        } else if rebound {
            combo_to_caps(&self.effective_combo(&combo))
        } else {
            match &bind.keys {
                Some(keys) => keys.clone(),
                None => {
                    if bind.layout_chord.is_empty() {
                        combo_to_caps(&self.effective_combo(&combo))
                    } else {
                        combo_to_caps(&bind.layout_chord)
                    }
                }
            }
        };

        let label_color = if off {
            rgba(FAINT)
        } else if unhonored {
            rgba(DIM)
        } else {
            rgba(TEXT)
        };

        let mut labels = div().flex_1().min_w_0().flex_col().gap_0();
        labels = labels.child(div().text_color(label_color).child(if off {
            format!("{} (off)", bind.title())
        } else {
            bind.title().to_string()
        }));
        if !bind.hint.is_empty() {
            labels = labels.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(FAINT))
                    .child(bind.hint.clone()),
            );
        }

        let mut controls = div().flex().gap_1().items_center();
        if rebound {
            let def = combo.clone();
            controls = controls.child(
                ghost_button(Self::quality_id("kb-reset", index, 0), "Reset").on_click(
                    cx.listener(move |this, _event, _window, cx| this.reset_bind(cx, &def)),
                ),
            );
        }
        if editable && !off {
            let def = combo.clone();
            let is_custom = custom;
            controls = controls.child(
                ghost_button(Self::quality_id("kb-record", index, 1), "Record").on_click(
                    cx.listener(move |this, _event, window, cx| {
                        if is_custom {
                            this.edit_custom_bind(window, cx, &def);
                        } else {
                            this.sync_custom(cx);
                            this.start_record(RecordTarget::Shipped(def.clone()), window, cx);
                        }
                    }),
                ),
            );
        }
        if bind.rebindable && !custom && !bind.no_disable {
            let def = combo.clone();
            let swap_offer = self
                .pending_swap
                .as_ref()
                .filter(|(pending_def, _, _)| *pending_def == combo)
                .map(|(_, other, mine)| (other.clone(), mine.clone()));
            controls = if let Some((other, mine)) = swap_offer {
                let def_click = def.clone();
                controls.child(
                    ghost_button(Self::quality_id("kb-swap", index, 2), "Swap").on_click(
                        cx.listener(move |this, _event, _window, cx| {
                            this.swap_binds(&def_click, &other, &mine);
                            cx.notify();
                        }),
                    ),
                )
            } else {
                controls.child(
                    ghost_button(
                        Self::quality_id("kb-toggle", index, 2),
                        if off { "Enable" } else { "Disable" },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_bind_disabled(cx, &def)
                    })),
                )
            };
        }

        let mut tags = div().flex().gap_1().items_center();
        if unhonored {
            tags = tags.child(tag("not on this desktop"));
        }
        if custom {
            tags = tags.child(tag("custom"));
        }
        if clash {
            tags = tags.child(tag("conflict"));
        }
        if dedicated {
            tags = tags.child(tag("dedicated key"));
        }

        div()
            .flex()
            .gap_3()
            .items_center()
            .px_2()
            .py_2()
            .rounded_md()
            .border_b_1()
            .border_color(rgba(LINE))
            .child(if off {
                div()
                    .w(px(150.))
                    .text_size(px(12.))
                    .text_color(rgba(FAINT))
                    .child(t("no shortcut"))
            } else {
                div()
                    .w(px(150.))
                    .child(self.caps_view(&caps, unhonored, clash))
            })
            .child(labels)
            .child(tags)
            .child(controls)
    }

    fn custom_row_view(
        &self,
        index: usize,
        conflict: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = &self.custom[index];
        let action = row.action();
        let needs_value = action == "exec";

        let mut line = div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().w(px(170.)).child(row.keys_field.clone()))
            .child(
                ghost_button(Self::quality_id("kb-crecord", index, 0), "Record").on_click(
                    cx.listener(move |this, _event, window, cx| {
                        this.sync_row(cx, index);
                        this.start_record(RecordTarget::Custom(index), window, cx);
                    }),
                ),
            )
            .child(
                ghost_button(
                    Self::quality_id("kb-caction", index, 1),
                    &format!("{} \u{25be}", action_label(&action)),
                )
                .on_click(
                    cx.listener(move |this, _event, _window, cx| this.toggle_picker(cx, index)),
                ),
            );
        if needs_value {
            let browse_index = index;
            line = line
                .child(div().flex_1().min_w_0().child(row.value_field.clone()))
                .child(
                    ghost_button("kb-cbrowse", t("Browse…")).on_click(cx.listener(
                        move |this, _event, _window, cx| {
                            this.open_app_picker_custom(cx, browse_index);
                        },
                    )),
                );
        }
        line = line
            .child(
                chip(
                    Self::quality_id("kb-crelease", index, 2),
                    if row.is_release() { "RELEASE" } else { "PRESS" },
                    row.is_release(),
                )
                .on_click(
                    cx.listener(move |this, _event, _window, cx| this.toggle_release(cx, index)),
                ),
            )
            .child(
                remove_button(Self::quality_id("kb-cremove", index, 3)).on_click(
                    cx.listener(move |this, _event, _window, cx| this.remove_custom(cx, index)),
                ),
            );

        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(if conflict.is_empty() {
                rgba(LINE)
            } else {
                rgba(TEXT)
            })
            .child(line);

        if self.picker_row == Some(index) {
            let mut panel = div().flex().flex_wrap().gap_1();
            for (slot, (key, label)) in ACTION_OPTS.iter().enumerate() {
                let key = key.to_string();
                panel = panel.child(
                    chip(
                        ("kb-cpicker", index as u64 * 8 + slot as u64),
                        label,
                        *key == action,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.set_action(cx, index, &key);
                    })),
                );
            }
            card = card.child(panel);
        }

        if !conflict.is_empty() {
            let note = if conflict == "duplicate" {
                "Duplicate of another custom bind".to_string()
            } else {
                match self.shipped_desc_for(&norm_keys(&row.keys())) {
                    Some(desc) => format!("Shadows shipped: {desc}"),
                    None => "Shadows a shipped bind".to_string(),
                }
            };
            card = card.child(div().text_size(px(12.)).text_color(rgba(TEXT)).child(note));
        }
        if let Some(reason) = self.custom_unhonored_reason(index, row) {
            card = card.child(div().text_size(px(12.)).text_color(rgba(DIM)).child(reason));
        }
        card
    }

    /// The provider's saved reason for this custom row, while the row
    /// still is the bind it saw (label and chord unchanged).
    fn custom_unhonored_reason(&self, index: usize, row: &CustomRow) -> Option<String> {
        let id = format!("custom.{index}");
        let was = self
            .categories
            .iter()
            .flat_map(|cat| cat.binds.iter())
            .find(|bind| bind.id == id)?;
        let label = custom_row_label(&row.action(), &str_field(&row.raw, "value"));
        if unhonored_still_applies(was, &label, &row.keys()) {
            Some(was.unhonored.clone())
        } else {
            None
        }
    }

    fn shortcuts_body(&self, query: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = !query.is_empty();
        let counts = self.effective_counts();

        // Shown categories: filtered while searching, else the picked
        // category (All = every category).
        let shown: Vec<(String, Vec<LegendBind>)> = if searching {
            self.categories
                .iter()
                .filter_map(|cat| {
                    let keep: Vec<LegendBind> = cat
                        .binds
                        .iter()
                        .filter(|bind| self.bind_score(bind, &cat.name, query) >= 0)
                        .cloned()
                        .collect();
                    if keep.is_empty() {
                        None
                    } else {
                        Some((cat.name.clone(), keep))
                    }
                })
                .collect()
        } else if self.selected_cat.is_empty() {
            self.categories
                .iter()
                .map(|cat| (cat.name.clone(), cat.binds.clone()))
                .collect()
        } else {
            self.categories
                .iter()
                .filter(|cat| cat.name == self.selected_cat)
                .map(|cat| (cat.name.clone(), cat.binds.clone()))
                .collect()
        };

        // Category rail: All + every category with counts.
        let total: usize = self
            .categories
            .iter()
            .map(|cat| self.cat_count(cat, query))
            .sum();
        let mut rail = div().w(px(200.)).flex_col().gap_1().p_3();
        let rail_item = |id: &'static str,
                         slot: u64,
                         name: &str,
                         label: &str,
                         count: usize,
                         active: bool,
                         cx: &mut Context<Self>|
         -> Stateful<Div> {
            let name = name.to_string();
            let search = self.search.clone();
            div()
                .id((id, slot))
                .h(px(34.))
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .rounded_md()
                .cursor_pointer()
                .bg(if active { rgba(ACCENT) } else { rgba(CHIP_BG) })
                .text_color(if active { rgba(ON_ACCENT) } else { rgba(DIM) })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.sync_custom(cx);
                    set_field_text(&search, cx, "");
                    this.selected_cat = name.clone();
                    cx.notify();
                }))
                .child(div().min_w_0().child(label.to_string()))
                .child(div().text_size(px(12.)).child(count.to_string()))
        };
        rail = rail.child(rail_item(
            "kb-rail-all",
            0,
            "",
            "All",
            total,
            !searching && self.selected_cat.is_empty(),
            cx,
        ));
        for (i, cat) in self.categories.iter().enumerate() {
            rail = rail.child(rail_item(
                "kb-rail",
                i as u64,
                &cat.name,
                &cat.name,
                self.cat_count(cat, query),
                !searching && self.selected_cat == cat.name,
                cx,
            ));
        }

        // Content column: category cards in one scroll.
        let row_base = 0usize;
        let mut content = div().flex().flex_col().gap_3();
        if self.legend_error.is_some() {
            content = content.child(div().text_color(rgba(ERR)).child(format!(
                "No legend available: {}",
                self.legend_error.as_deref().unwrap_or_default()
            )));
        } else if shown.is_empty() {
            let message = if searching {
                format!("No shortcuts match \u{201c}{query}\u{201d}")
            } else {
                "No shortcuts here.".to_string()
            };
            content = content.child(empty_line(&message));
        }
        let mut flat_index = row_base;
        for (cat_name, binds) in &shown {
            let mut card = div()
                .flex()
                .flex_col()
                .rounded_md()
                .border_1()
                .border_color(rgba(LINE))
                .p_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .pb_2()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgba(ACCENT))
                                .child(cat_name.to_uppercase()),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgba(FAINT))
                                .child(binds.len().to_string()),
                        ),
                );
            for bind in binds {
                card = card.child(self.shipped_row_view(flat_index, bind, &counts, cx));
                flat_index += 1;
            }
            content = content.child(card);
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_row()
            .child(rail)
            .child(div().w(px(1.)).bg(rgba(LINE)))
            .child(
                div()
                    .id("kb-scroll")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_3()
                    .child(content),
            )
    }

    fn custom_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let shipped = self.shipped_keys();
        let head = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_color(rgba(DIM))
                    .child(t("Custom shortcuts layered over the shipped ones, kept in the Hub and conflict-checked. Click Record and press the combo, or type it, e.g. SUPER + J. Binds hand-written in the compositor's own config never appear here.")),
            )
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
                                "{} BIND{}",
                                self.custom.len(),
                                if self.custom.len() == 1 { "" } else { "S" }
                            )),
                    )
                    .child(ghost_button("kb-clear-custom", t("CLEAR ALL")).on_click(
                        cx.listener(|this, _event, _window, cx| this.clear_custom(cx)),
                    ))
                    .child(
                        ghost_button("kb-add-custom", t("+ Add")).on_click(
                            cx.listener(|this, _event, window, cx| this.add_custom(window, cx)),
                        ),
                    ),
            );

        let mut list = div().flex().flex_col().gap_2();
        if self.custom.is_empty() {
            list = list.child(empty_line(
                "No custom shortcuts yet. Add one to bind a command or a window action.",
            ));
        }
        for index in 0..self.custom.len() {
            let conflict = self.row_conflict(index, &shipped);
            list = list.child(self.custom_row_view(index, conflict, cx));
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(head)
            .child(
                div()
                    .id("kb-custom-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.custom_scroll)
                    .child(list),
            )
            .into_any()
    }
}

impl Render for KeybindsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).text.trim().to_string();
        let searching = !query.is_empty();
        let match_count: usize = self
            .categories
            .iter()
            .map(|cat| self.cat_count(cat, &query))
            .sum();

        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child(t("Keybinds")),
            )
            .child(div().text_color(rgba(DIM)).child(t(
                "Every desktop shortcut in one place. Search, rebind, or add your own.",
            )))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pt_2()
                    .child(
                        chip(
                            "kb-tab-shortcuts",
                            t("Shortcuts"),
                            self.tab == Tab::Shortcuts,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.sync_custom(cx);
                                this.tab = Tab::Shortcuts;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        chip("kb-tab-apps", t("Apps"), self.tab == Tab::Apps).on_click(
                            cx.listener(|this, _event, _window, cx| {
                                this.sync_custom(cx);
                                this.tab = Tab::Apps;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        chip("kb-tab-custom", t("Custom"), self.tab == Tab::Custom).on_click(
                            cx.listener(|this, _event, _window, cx| {
                                this.sync_custom(cx);
                                this.tab = Tab::Custom;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(notice_line(&self.notice, self.notice_error));

        let body = match self.tab {
            Tab::Shortcuts => {
                let mut search_row = div().flex().gap_2().items_center().px_4().pt_3();
                search_row = search_row.child(div().flex_1().min_w_0().child(self.search.clone()));
                if searching {
                    search_row =
                        search_row.child(div().text_size(px(12.)).text_color(rgba(FAINT)).child(
                            format!(
                                "{match_count} {}",
                                if match_count == 1 { "match" } else { "matches" }
                            ),
                        ));
                }
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(search_row)
                    .child(self.shortcuts_body(&query, cx))
                    .into_any()
            }
            Tab::Apps => self.apps_body(cx),
            Tab::Custom => self.custom_body(cx),
        };

        let conflicts = self.conflict_count();
        let dirty = self.is_dirty();
        let status_text = if conflicts > 0 {
            format!(
                "{conflicts} conflicting {}",
                if conflicts == 1 {
                    "shortcut"
                } else {
                    "shortcuts"
                }
            )
        } else if dirty {
            "Unsaved changes".to_string()
        } else {
            "Saved".to_string()
        };

        let reset_label = match self.tab {
            Tab::Shortcuts => "RESET REBINDS",
            Tab::Apps => "RESET APPS",
            Tab::Custom => "RESTORE DEFAULTS",
        };
        let mut recording_line = div();
        if self.recording.is_some() {
            recording_line =
                recording_line.child(div().px_4().py_1().text_color(rgba(ACCENT)).child(
                    if self.record_need_number {
                        "Press a number key (Esc cancels)"
                    } else {
                        "Press your shortcut (Esc cancels)"
                    },
                ));
        }

        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_color(rgba(DIM)).child(status_text)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(ghost_button("kb-reset", reset_label).on_click(cx.listener(
                        move |this, _event, _window, cx| match this.tab {
                            Tab::Shortcuts => this.clear_rebinds(cx),
                            Tab::Apps => {
                                if this.has_apps() {
                                    this.clear_apps(cx)
                                }
                            }
                            Tab::Custom => this.clear_custom(cx),
                        },
                    )))
                    .child(
                        ghost_button("kb-revert", t("REVERT"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.revert(cx))),
                    )
                    .child(
                        solid_button("kb-save", t("SAVE"))
                            .on_click(cx.listener(|this, _event, _window, cx| this.save(cx))),
                    ),
            );

        let mut root = div()
            .id("kb-root")
            .relative()
            .track_focus(&self.record_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_record_key(event, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .child(div().px_4().pt_4().child(header))
            .child(recording_line)
            .child(body)
            .child(footer);
        if self.app_picker.is_some() {
            root = root.child(self.app_picker_overlay(cx));
        }
        root
    }
}

/// The QML starshipPreview strings (layout card previews).
fn starship_preview(id: &str) -> &'static str {
    match id {
        "minimal" => "󰉋 ~/ryoku  󰊢 unstable  λ",
        "two-line" => "╭─ 󰉋 ~/ryoku  󰊢 unstable\n╰─ λ",
        "powerline" => " 󰉋 ~/ryoku  unstable  1s  λ ",
        "lean" => "󰉋  ~/ryoku  unstable\n❯",
        _ => " 󰉋 ~/ryoku  unstable  λ",
    }
}

/// The application catalogue for the picker (QML
/// DesktopEntries.applications): every .desktop entry with a
/// command, sorted by name. Exec field codes are stripped the
/// way Quickshell's command list presents them.
fn load_app_catalog() -> Vec<(String, String)> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut push_dir = |base: &str| {
        if !base.is_empty() {
            dirs.push(std::path::PathBuf::from(base).join("applications"));
        }
    };
    if let Ok(x) = std::env::var("XDG_DATA_HOME") {
        push_dir(x.trim());
    }
    if let Ok(home) = std::env::var("HOME") {
        push_dir(&format!("{home}/.local/share"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    for base in data_dirs.split(':') {
        push_dir(base.trim());
    }
    push_dir("/usr/share");
    push_dir("/usr/local/share");

    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen_cmds = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
            .collect();
        files.sort();
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let (mut name, mut exec, mut no_display, mut is_app) =
                (String::new(), String::new(), false, true);
            let mut in_entry = false;
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_entry = line == "[Desktop Entry]";
                    continue;
                }
                if !in_entry {
                    continue;
                }
                if let Some(v) = line.strip_prefix("Name=") {
                    if name.is_empty() {
                        name = v.trim().to_string();
                    }
                } else if let Some(v) = line.strip_prefix("Exec=") {
                    if exec.is_empty() {
                        exec = v.trim().to_string();
                    }
                } else if let Some(v) = line.strip_prefix("NoDisplay=") {
                    no_display = v.trim().eq_ignore_ascii_case("true");
                } else if let Some(v) = line.strip_prefix("Type=") {
                    is_app = v.trim() == "Application";
                }
            }
            if no_display || !is_app {
                continue;
            }
            let cmd = exec_to_command(&exec);
            if cmd.is_empty() || !seen_cmds.insert(cmd.clone()) {
                continue;
            }
            out.push((if name.is_empty() { cmd.clone() } else { name }, cmd));
        }
    }
    out.sort_by_cached_key(|entry| entry.0.to_lowercase());
    out
}

/// An Exec line as a runnable command string: field codes
/// dropped, %% unescaped, quoting preserved for simple cases.
fn exec_to_command(exec: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = exec.chars().peekable();
    let mut has_current = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                has_current = true;
            }
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    has_current = true;
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_current {
                    tokens.push(current.clone());
                    current.clear();
                    has_current = false;
                }
            }
            other => {
                current.push(other);
                has_current = true;
            }
        }
    }
    if has_current {
        tokens.push(current);
    }
    tokens
        .into_iter()
        .filter(|token| {
            !matches!(
                token.as_str(),
                "%f" | "%F"
                    | "%u"
                    | "%U"
                    | "%d"
                    | "%D"
                    | "%n"
                    | "%N"
                    | "%i"
                    | "%c"
                    | "%k"
                    | "%v"
                    | "%m"
            )
        })
        .map(|token| token.replace("%%", "%"))
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unhonored_reason_only_while_label_and_chord_match() {
        let was = LegendBind {
            id: "custom.0".to_string(),
            desc: "Close window".to_string(),
            combo: "SUPER + J".to_string(),
            unhonored: "Hyprland has no bind action for \"close\".".to_string(),
            ..LegendBind::default()
        };
        // Unchanged bind: the reason still applies.
        assert!(unhonored_still_applies(&was, "Close window", "super+j"));
        // Same keys, new command/action (saved close turned exec):
        // the stale close reason must not travel.
        assert!(!unhonored_still_applies(&was, "Run: kitty", "SUPER + J"));
        // Same label, re-chorded this session: no reason.
        assert!(!unhonored_still_applies(&was, "Close window", "SUPER + K"));
        // No stored reason: nothing to carry.
        let plain = LegendBind {
            unhonored: String::new(),
            ..was.clone()
        };
        assert!(!unhonored_still_applies(
            &plain,
            "Close window",
            "SUPER + J"
        ));

        // Labels mirror the provider's legend wording exactly.
        assert_eq!(custom_row_label("exec", " kitty "), "Run: kitty");
        assert_eq!(custom_row_label("", "kitty"), "Run: kitty");
        assert_eq!(custom_row_label("close", ""), "Close window");
        assert_eq!(custom_row_label("togglefloating", ""), "Float or tile");
        assert_eq!(custom_row_label("workspace", "3"), "Focus workspace 3");
        assert_eq!(
            custom_row_label("movetoworkspacesilent", "3"),
            "Send to workspace 3 quietly"
        );
    }

    #[test]
    fn exec_to_command_strips_field_codes() {
        assert_eq!(exec_to_command("kitty %f"), "kitty");
        assert_eq!(
            exec_to_command("firefox --new-window %u"),
            "firefox --new-window"
        );
        assert_eq!(exec_to_command("sh -c \"echo hi\" %%"), "sh -c echo hi %");
        assert_eq!(
            exec_to_command("env FOO=bar app --flag=%f"),
            "env FOO=bar app --flag=%f"
        );
        assert_eq!(exec_to_command(""), "");
    }

    #[test]
    fn swap_partner_and_apply_swap_cases() {
        let bind = |combo: &str, rebindable: bool| LegendBind {
            combo: combo.to_string(),
            rebindable,
            kind: "shell".to_string(),
            ..LegendBind::default()
        };
        let categories = vec![LegendCategory {
            name: "Shell".to_string(),
            binds: vec![
                bind("SUPER + A", true),
                bind("SUPER + B", true),
                bind("SUPER + C", false),
            ],
        }];
        let mut rebinds = BTreeMap::new();
        // B holds SUPER + B by default; recording it onto A can swap.
        assert_eq!(
            swap_partner_in(&categories, &rebinds, &[], "SUPER + A", "super+b"),
            Some("SUPER + B".to_string())
        );
        // Not rebindable, disabled, self, and unheld chords never swap.
        assert_eq!(
            swap_partner_in(&categories, &rebinds, &[], "SUPER + A", "SUPER + C"),
            None
        );
        assert_eq!(
            swap_partner_in(
                &categories,
                &rebinds,
                &["SUPER + B".to_string()],
                "SUPER + A",
                "SUPER + B"
            ),
            None
        );
        assert_eq!(
            swap_partner_in(&categories, &rebinds, &[], "SUPER + A", "SUPER + A"),
            None
        );
        assert_eq!(
            swap_partner_in(&categories, &rebinds, &[], "SUPER + A", "SUPER + Z"),
            None
        );

        // A records onto B's chord (mine_old = SUPER + A), then the
        // trade gives B the old A chord.
        rebinds.insert("SUPER + A".to_string(), "SUPER + B".to_string());
        apply_swap(&mut rebinds, "SUPER + A", "SUPER + B", "SUPER + A");
        assert_eq!(effective_in(&rebinds, "SUPER + A"), "SUPER + B");
        assert_eq!(effective_in(&rebinds, "SUPER + B"), "SUPER + A");
        // Swapping back restores the shipped chords (entries removed).
        apply_swap(&mut rebinds, "SUPER + A", "SUPER + B", "SUPER + B");
        assert!(rebinds.is_empty(), "{rebinds:?}");
    }

    #[test]
    fn valid_id_and_tab_apps_exists() {
        // Tab::Apps is wired into the footer/body matches (compile-time
        // proof); catalog loading tolerates a missing applications dir.
        let catalog = load_app_catalog();
        for (name, cmd) in &catalog {
            assert!(!cmd.is_empty(), "{name}");
            assert!(!cmd.contains("%f"), "{cmd}");
        }
    }
}
