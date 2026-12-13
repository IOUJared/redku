//! A single-line text field following GPUI's official input example:
//! focus tracking, action-driven editing, and the platform text-input
//! handler for IME commits (Wayland text-input-v3 on Linux).
//!
//! Bounds-for-range is approximate (the field's own bounds): candidate
//! window positioning is a refinement, not part of the input contract.

use std::ops::Range;

use gpui::{
    actions, div, prelude::*, px, rgba, App, Bounds, Context, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, Pixels, UTF16Selection, Window,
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
        self.cursor = 0;
        cx.notify();
    }

    fn end(&mut self, _: &End, _window: &mut Window, cx: &mut Context<Self>) {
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = _window.focused(cx).as_ref() == Some(&self.focus_handle);
        let shown = if self.text.is_empty() {
            self.placeholder.clone()
        } else if self.password {
            mask_text(&self.text, self.cursor, focused)
        } else if focused {
            let mut shown = self.text.clone();
            shown.insert(self.cursor, '\u{258f}');
            shown
        } else {
            self.text.clone()
        };
        let dimmed = self.text.is_empty();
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
            .child(shown);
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
        assert_eq!(clamp_marked("abcd", 3..1), 3..3);
    }
}
