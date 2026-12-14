//! A single-line text field following GPUI's official input example:
//! focus tracking, action-driven editing, and the platform text-input
//! handler for IME commits (Wayland text-input-v3 on Linux).
//!
//! Bounds-for-range is approximate (the field's own bounds): candidate
//! window positioning is a refinement, not part of the input contract.

use std::ops::Range;
use std::time::{Duration, Instant};

use gpui::{
    actions, div, prelude::*, px, rgba, App, Bounds, Context, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, Pixels, Subscription, UTF16Selection, Window,
};

actions!(
    hub_text_field,
    [Backspace, Delete, Left, Right, Home, End, SelectAll, Submit]
);

/// Emitted when the user presses Enter in the field (the QML
/// fields' accepted signal). Pages that want Enter-to-accept
/// subscribe to this.
#[allow(dead_code)] // subscribed to by page parity slices as they land
pub struct Submitted(pub String);

impl EventEmitter<Submitted> for TextField {}

pub struct TextField {
    focus_handle: FocusHandle,
    pub text: String,
    cursor: usize, // byte index in text
    marked: Option<Range<usize>>,
    placeholder: String,
    password: bool,
    // Caret blink: visible for BLINK_HALF_MS, hidden for the next,
    // phase reset by focus gain and every edit. blink_gen scopes
    // the notify loop to the current focus session.
    blink_since: Instant,
    blink_gen: u64,
    focus_subs: Vec<Subscription>,
}

/// Half-period of the caret blink (visible 530 ms, hidden 530 ms).
const BLINK_HALF_MS: u128 = 530;

fn blink_visible(now: Instant, since: Instant) -> bool {
    (now.duration_since(since).as_millis() / BLINK_HALF_MS).is_multiple_of(2)
}

impl TextField {
    pub fn new(cx: &mut Context<Self>, placeholder: &str) -> TextField {
        TextField {
            focus_handle: cx.focus_handle(),
            text: String::new(),
            cursor: 0,
            marked: None,
            placeholder: placeholder.to_string(),
            password: false,
            blink_since: Instant::now(),
            blink_gen: 0,
            focus_subs: Vec::new(),
        }
    }

    /// A field that echoes bullets instead of the typed text
    /// (passphrases, keyring passwords), like QML's echoMode.
    pub fn new_password(cx: &mut Context<Self>, placeholder: &str) -> TextField {
        let mut field = Self::new(cx, placeholder);
        field.password = true;
        field
    }

    #[allow(dead_code)] // toggled by pages as they migrate to password fields
    pub fn set_password(&mut self, on: bool) {
        self.password = on;
    }

    /// Programmatic text replacement keeping cursor/marked valid
    /// (cursor lands at the end, any marked range drops). Prefer
    /// this over assigning `text` directly, which leaves the cursor
    /// pointing past the new contents.
    pub fn set_text(&mut self, text: String) {
        self.text = text;
        self.cursor = self.text.len();
        self.marked = None;
        self.blink_since = Instant::now();
    }

    /// Registers the caret-blink focus listeners (once, from
    /// prepaint where a Window is available): focus gain starts a
    /// notify loop that re-renders at blink cadence while focused;
    /// focus loss (or the next gain) invalidates it via blink_gen.
    fn register_blink_listeners(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_subs.is_empty() {
            return;
        }
        let handle = self.focus_handle.clone();
        let sub = cx.on_focus(&handle, window, |this, _window, cx| {
            this.blink_since = Instant::now();
            this.blink_gen += 1;
            let gen = this.blink_gen;
            cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(265))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.blink_gen != gen {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            })
            .detach();
        });
        self.focus_subs.push(sub);
        let handle = self.focus_handle.clone();
        let sub = cx.on_focus_out(&handle, window, |this, _event, _window, _cx| {
            this.blink_gen += 1;
        });
        self.focus_subs.push(sub);
    }

    fn submit(&mut self, _: &Submit, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(Submitted(self.text.clone()));
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn utf16_len(&self) -> usize {
        self.text.encode_utf16().count()
    }

    fn byte_to_utf16(&self, byte_pos: usize) -> usize {
        self.text[..byte_pos.min(self.text.len())]
            .encode_utf16()
            .count()
    }

    fn utf16_to_byte(&self, utf16_pos: usize) -> usize {
        let mut units = 0usize;
        for (byte_pos, ch) in self.text.char_indices() {
            if units >= utf16_pos {
                return byte_pos;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }

    fn clamp_cursor(&mut self) {
        self.cursor = clamped_byte_pos(&self.text, self.cursor);
    }

    /// Restores cursor/marked invariants after a caller assigned
    /// `text` directly: a stale cursor beyond the new contents used
    /// to panic the next keystroke's replace_range.
    fn sanitize(&mut self) {
        self.clamp_cursor();
        if let Some(marked) = self.marked.take() {
            self.marked = Some(clamp_marked(&self.text, marked));
        }
    }

    fn backspace(&mut self, _: &Backspace, _window: &mut Window, cx: &mut Context<Self>) {
        self.sanitize();
        self.blink_since = Instant::now();
        if self.cursor > 0 {
            let prev = self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(index, _)| index)
                .unwrap_or(0);
            self.text.replace_range(prev..self.cursor, "");
            self.cursor = prev;
            self.marked = None;
            cx.notify();
        }
    }

    fn delete(&mut self, _: &Delete, _window: &mut Window, cx: &mut Context<Self>) {
        self.sanitize();
        self.blink_since = Instant::now();
        if self.cursor < self.text.len() {
            let next = self.text[self.cursor..]
                .char_indices()
                .nth(1)
                .map(|(index, _)| self.cursor + index)
                .unwrap_or(self.text.len());
            self.text.replace_range(self.cursor..next, "");
            cx.notify();
        }
    }

    fn left(&mut self, _: &Left, _window: &mut Window, cx: &mut Context<Self>) {
        self.sanitize();
        self.blink_since = Instant::now();
        if self.cursor > 0 {
            self.cursor = self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(index, _)| index)
                .unwrap_or(0);
            cx.notify();
        }
    }

    fn right(&mut self, _: &Right, _window: &mut Window, cx: &mut Context<Self>) {
        self.sanitize();
        self.blink_since = Instant::now();
        if self.cursor < self.text.len() {
            self.cursor = self.text[self.cursor..]
                .char_indices()
                .nth(1)
                .map(|(index, _)| self.cursor + index)
                .unwrap_or(self.text.len());
            cx.notify();
        }
    }

    fn home(&mut self, _: &Home, _window: &mut Window, cx: &mut Context<Self>) {
        self.blink_since = Instant::now();
        self.cursor = 0;
        cx.notify();
    }

    fn end(&mut self, _: &End, _window: &mut Window, cx: &mut Context<Self>) {
        self.blink_since = Instant::now();
        self.cursor = self.text.len();
        cx.notify();
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor = self.text.len();
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }
}

/// Clamps a byte position into `text` at a char boundary.
fn clamped_byte_pos(text: &str, pos: usize) -> usize {
    let mut pos = pos.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// Clamps a marked range into `text` (see TextField::sanitize).
fn clamp_marked(text: &str, marked: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let start = clamped_byte_pos(text, marked.start);
    let end = clamped_byte_pos(text, marked.end).max(start);
    start..end
}

/// Renders a password field's contents: one bullet per char,
/// with the cursor bar inserted at the cursor's char position
/// when focused.
pub fn mask_text(text: &str, cursor_byte: usize, show_cursor: bool) -> String {
    let char_pos = text[..cursor_byte.min(text.len())].chars().count();
    let mut shown = String::new();
    for (i, _) in text.chars().enumerate() {
        if show_cursor && i == char_pos {
            shown.push('\u{258f}');
        }
        shown.push('\u{2022}');
    }
    if show_cursor && char_pos == text.chars().count() {
        shown.push('\u{258f}');
    }
    shown
}

impl Focusable for TextField {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = window.focused(cx).as_ref() == Some(&self.focus_handle);
        let (display, caret_at, dimmed) = if self.text.is_empty() {
            (self.placeholder.clone(), 0usize, true)
        } else if self.password {
            let masked = mask_text(&self.text, self.cursor, false);
            let byte_pos = self.text[..self.cursor.min(self.text.len())]
                .chars()
                .count()
                * '\u{2022}'.len_utf8();
            (masked, byte_pos, false)
        } else {
            (self.text.clone(), self.cursor, false)
        };
        // The caret is a full-block span at the cursor whose color
        // blinks (accent <-> field background): occupying layout
        // space either way, so the text never shifts as it blinks.
        let content: gpui::AnyElement = if focused {
            let at = caret_at.min(display.len());
            let (before, after) = display.split_at(at);
            let caret_color = if blink_visible(Instant::now(), self.blink_since) {
                rgba(0x7aa2f7ff)
            } else {
                rgba(0x1a1d24ff)
            };
            div()
                .flex()
                .flex_row()
                .child(before.to_string())
                .child(div().text_color(caret_color).child("\u{258e}"))
                .child(after.to_string())
                .into_any_element()
        } else {
            div().child(display).into_any_element()
        };
        let inner = div()
            .id("text-field")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::submit))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    window.focus(&this.focus_handle, cx);
                }),
            )
            .min_h(px(36.))
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(if focused {
                rgba(0x7aa2f7ff)
            } else {
                rgba(0x3b4252ff)
            })
            .bg(rgba(0x1a1d24ff))
            .text_color(if dimmed {
                rgba(0x565f89ff)
            } else {
                rgba(0xe6e9f0ff)
            })
            .child(content);
        TextFieldElement {
            field: cx.entity().clone(),
            inner,
        }
    }
}

/// Wraps the styled div and registers this entity as the window's text
/// input handler during paint — the step that makes the platform enable
/// text input (Wayland text-input-v3 commits) for the focused field.
/// Mirrors GPUI's official input example.
struct TextFieldElement {
    field: gpui::Entity<TextField>,
    inner: gpui::Stateful<gpui::Div>,
}

impl gpui::Element for TextFieldElement {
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
        cx: &mut App,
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
        cx: &mut App,
    ) -> Self::PrepaintState {
        if self.field.read(cx).focus_subs.is_empty() {
            self.field
                .update(cx, |field, cx| field.register_blink_listeners(window, cx));
        }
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
        cx: &mut App,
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
        let focus_handle = self.field.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            gpui::ElementInputHandler::new(bounds, self.field.clone()),
            cx,
        );
    }
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let start = self.utf16_to_byte(range_utf16.start);
        let end = self.utf16_to_byte(range_utf16.end).max(start);
        *adjusted_range = Some(self.byte_to_utf16(start)..self.byte_to_utf16(end));
        Some(self.text[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let cursor = self.byte_to_utf16(self.cursor);
        Some(UTF16Selection {
            range: cursor..cursor,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|range| self.byte_to_utf16(range.start)..self.byte_to_utf16(range.end))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sanitize();
        self.blink_since = Instant::now();
        let (start, end) = match range {
            Some(range_utf16) => (
                self.utf16_to_byte(range_utf16.start),
                self.utf16_to_byte(range_utf16.end),
            ),
            None => (self.cursor, self.cursor),
        };
        let start = start.min(self.text.len());
        let end = end.max(start).min(self.text.len());
        self.text.replace_range(start..end, new_text);
        self.cursor = start + new_text.len();
        self.clamp_cursor();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_text_in_range(range, new_text, window, cx);
        self.marked = new_selected_range.map(|range_utf16| {
            self.utf16_to_byte(range_utf16.start)..self.utf16_to_byte(range_utf16.end)
        });
        let _ = self.marked.clone();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.byte_to_utf16(self.cursor))
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.utf16_len())
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp_marked, clamped_byte_pos, mask_text};

    #[test]
    fn mask_text_cases() {
        // Unfocused: bullets only.
        assert_eq!(mask_text("hunter2", 7, false), "•••••••");
        // Focused at end: cursor bar after the bullets.
        assert_eq!(mask_text("hunter2", 7, true), "•••••••▏");
        // Focused in the middle (byte cursor after "hun").
        assert_eq!(mask_text("hunter2", 3, true), "•••▏••••");
        // Empty text shows just the cursor.
        assert_eq!(mask_text("", 0, true), "▏");
        assert_eq!(mask_text("", 0, false), "");
        // Multibyte chars count once.
        assert_eq!(mask_text("päss", 6, false), "••••");
    }

    #[test]
    fn clamp_positions_after_external_text_assignment() {
        // Regression: callers assigning `text` directly (Escape-clear)
        // left the cursor past the new end; the next keystroke's
        // replace_range panicked and took the surface down.
        assert_eq!(clamped_byte_pos("", 9), 0);
        assert_eq!(clamped_byte_pos("abc", 9), 3);
        assert_eq!(clamped_byte_pos("abc", 2), 2);
        // Mid-char positions walk back to the boundary ("ä" is 2 bytes).
        assert_eq!(clamped_byte_pos("ä", 1), 0);
        assert_eq!(clamped_byte_pos("ä", 2), 2);

        assert_eq!(clamp_marked("", 5..9), 0..0);
        assert_eq!(clamp_marked("abcd", 2..99), 2..4);
        assert_eq!(
            clamp_marked("abcd", std::ops::Range { start: 3, end: 1 }),
            3..3
        );
    }

    #[test]
    fn blink_visible_alternates_every_half_period() {
        use super::blink_visible;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        assert!(blink_visible(t0, t0));
        assert!(blink_visible(t0 + Duration::from_millis(529), t0));
        assert!(!blink_visible(t0 + Duration::from_millis(530), t0));
        assert!(!blink_visible(t0 + Duration::from_millis(1059), t0));
        assert!(blink_visible(t0 + Duration::from_millis(1060), t0));
    }
}
