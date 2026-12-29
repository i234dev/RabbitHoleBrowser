//! The menu of a text field: what it offers, and the edits it asks for. The
//! page hears of them as of the same edits made with the keyboard.

use rabbithole_dom::{ControlDirection, DocumentWeak, NodeId};

use crate::pointer::{is_text_entry, pointer_target};
use crate::scripting::{input_event_init, ScriptOutcome};
use crate::{ControlKind, Engine, Modifiers, Page};

/// What the menu of a field offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FieldMenu {
    pub cut: bool,
    pub copy: bool,
    pub paste: bool,
    pub select_all: bool,
}

/// An edit the user chose in that menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldEdit {
    Cut,
    Copy,
    Paste(String),
    SelectAll,
}

/// The field a menu was opened for: an edit reaches no other one.
#[derive(Debug, Clone)]
pub struct MenuField {
    document: DocumentWeak,
    node: NodeId,
}

impl MenuField {
    pub(crate) fn of(page: &Page, node: NodeId) -> MenuField {
        MenuField { document: page.doc.weak_identity(), node }
    }

    pub fn is(&self, other: &MenuField) -> bool {
        self.node == other.node && self.document.ptr_eq(&other.document)
    }
}

impl Page {
    /// The input or text area under viewport `(x, y)` that takes typed text.
    pub fn text_control_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let node = self.control_of(pointer_target(self, x, y)?)?;
        self.takes_text(node).then_some(node)
    }

    pub(crate) fn takes_text(&self, node: NodeId) -> bool {
        matches!(self.doc.tag(node), Some("input" | "textarea")) && is_text_entry(&self.doc, node)
            && !self.doc.form_control_disabled(node) && !self.doc.is_inert(node)
    }

    /// Is there a text field under viewport `(x, y)`, in a frame or not?
    fn has_field_at(&self, x: f32, y: f32) -> bool {
        if let Some((node, cx, cy)) = self.frame_at_viewport(x, y) {
            return self.frames.children.iter().find(|c| c.node == node).and_then(|c| c.page.as_ref()).is_some_and(|p| p.has_field_at(cx, cy));
        }
        self.text_control_at(x, y).is_some()
            || pointer_target(self, x, y).and_then(|n| self.doc.editing_host(n)).is_some_and(|host| !self.doc.is_inert(host))
    }

    /// The byte of the text of `control` nearest to document point `(x, y)`.
    pub fn control_index_at(&self, control: NodeId, x: f32, y: f32) -> usize {
        if self.control_kind(control) == ControlKind::TextArea {
            return self.textarea_index_at(&self.fonts, control, x, y);
        }
        let text = self.control_text(control);
        let at = x - self.rect_of(control).map_or(0.0, |r| r.x);
        let mut best = (f32::MAX, text.len());
        for i in text.char_indices().map(|(i, _)| i).chain([text.len()]) {
            if let Some(d) = self.caret_x(&self.fonts, control, i).map(|cx| (cx - at).abs()).filter(|d| *d < best.0) {
                best = (d, i);
            }
        }
        best.1
    }

    /// The focused field of this document alone, and what its menu offers.
    fn own_field_menu(&self) -> Option<(MenuField, FieldMenu)> {
        let doc = &self.doc;
        let focused = self.state.focused.filter(|&n| doc.is_connected(n) && !doc.is_inert(n))?;
        let field = |node| MenuField { document: doc.weak_identity(), node };
        if matches!(doc.tag(focused), Some("input" | "textarea")) {
            if !self.takes_text(focused) {
                return None;
            }
            let (selection, length) = (doc.control_selection(focused), self.control_text(focused).encode_utf16().count());
            let (selected, open) = (selection.start != selection.end, doc.attr(focused, "readonly").is_none());
            let copy = selected && self.control_kind(focused) != ControlKind::Password;
            return Some((field(focused), FieldMenu { cut: copy && open, copy, paste: open, select_all: selection.end - selection.start < length }));
        }
        let host = doc.editing_host(focused)?;
        let copy = doc.selection().is_some_and(|s| !s.is_collapsed() && doc.editing_host(s.start.node) == Some(host) && doc.editing_host(s.end.node) == Some(host));
        Some((field(host), FieldMenu { cut: copy, copy, paste: true, select_all: !doc.text_content(host).is_empty() }))
    }
}

impl Engine {
    /// The user pressed long at viewport `(x, y)`. A text field there takes
    /// the focus and the caret; what is selected in it stays so.
    pub fn press_field(&self, page: &mut Page, x: f32, y: f32) -> Option<ScriptOutcome> {
        page.has_field_at(x, y).then(|| self.press_field_in(page, x, y))
    }

    fn press_field_in(&self, page: &mut Page, x: f32, y: f32) -> ScriptOutcome {
        if let Some((node, cx, cy)) = page.frame_at_viewport(x, y) {
            let mut out = self.focus_element(page, Some(node));
            if out.navigation.is_none() {
                out.merge(self.in_child(page, node, |child| self.press_field_in(child, cx, cy)).unwrap_or_default());
            }
            return out;
        }
        let document = page.doc.weak_identity();
        let (dx, dy) = (x + page.page_scroll.0, y + page.page_scroll.1);
        if let Some(control) = page.text_control_at(x, y) {
            let selection = page.doc.control_selection(control);
            if page.state.focused == Some(control) && selection.start != selection.end {
                return ScriptOutcome::default();
            }
            let index = page.control_index_at(control, dx, dy);
            let mut out = self.focus_element(page, Some(control));
            if document.is_for(&page.doc) && page.state.focused == Some(control) {
                let at = page.control_text(control).get(..index).map_or(0, |t| t.encode_utf16().count());
                page.doc.set_control_selection(control, at, at, ControlDirection::None);
                out.relayout = true;
            }
            return out;
        }
        let Some((target, host)) = pointer_target(page, x, y).and_then(|n| Some((n, page.doc.editing_host(n)?))) else { return ScriptOutcome::default() };
        let mut out = ScriptOutcome::default();
        if page.state.focused.and_then(|n| page.doc.editing_host(n)) == Some(host) {
            if page.own_field_menu().is_some_and(|(_, menu)| menu.copy) {
                return out;
            }
        } else {
            out.merge(self.focus_element(page, Some(host)));
        }
        if document.is_for(&page.doc) && page.doc.is_connected(target) {
            let caret = page.host_press_caret(&page.fonts, dx, dy, target, host);
            self.change_document_selection(page, &mut out, |doc| doc.set_selection(caret, caret));
        }
        out
    }

    /// The text field that has the keyboard, in a frame of this process or
    /// not, and what its menu offers now.
    pub fn field_menu(&self, page: &Page) -> Option<(MenuField, FieldMenu)> {
        match self.keyboard_frame(page) {
            Some(node) => page.frames.children.iter().find(|c| c.node == node)?.page.as_ref().and_then(|child| self.field_menu(child)),
            None => page.own_field_menu(),
        }
    }

    /// Make `edit` in the field that has the keyboard, for an embedder whose
    /// own editing machinery is not in charge of it.
    pub fn field_edit(&self, page: &mut Page, edit: &FieldEdit) -> ScriptOutcome {
        if let Some(node) = self.keyboard_frame(page) {
            return self.in_child(page, node, |child| self.field_edit(child, edit)).unwrap_or_default();
        }
        let Some(focused) = self.sync_page_focus(page) else { return ScriptOutcome::default() };
        let mods = Modifiers { ctrl: true, ..Default::default() };
        let (key, text) = match edit {
            FieldEdit::Cut => ("x", ""),
            FieldEdit::Copy => ("c", ""),
            FieldEdit::Paste(text) => ("v", text.as_str()),
            FieldEdit::SelectAll => {
                if page.takes_text(focused) {
                    let length = page.control_text(focused).encode_utf16().count();
                    page.doc.set_control_selection(focused, 0, length, ControlDirection::None);
                    return ScriptOutcome { relayout: true, ..Default::default() };
                }
                return self.document_selection_key_default(page, "a", mods).unwrap_or_default();
            }
        };
        if let Some(out) = self.clipboard_key_default(page, key, mods, Some(text)) {
            return out;
        }
        // A field without a selection of its own (an address, a number).
        if matches!(edit, FieldEdit::Paste(_)) && page.takes_text(focused) && !page.doc.supports_control_selection(focused) && page.doc.attr(focused, "readonly").is_none() {
            return self.paste_at_end(page, focused, text);
        }
        ScriptOutcome::default()
    }

    fn paste_at_end(&self, page: &mut Page, node: NodeId, text: &str) -> ScriptOutcome {
        let text: String = text.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        let document = page.doc.weak_identity();
        let mut out = self.dispatch_event(page, node, "beforeinput", input_event_init("insertFromPaste", Some(&text), true));
        if out.default_prevented || out.navigation.is_some() || !document.is_for(&page.doc) || page.state.focused != Some(node) {
            return out;
        }
        let before = page.control_text(node);
        page.set_control_text(node, &format!("{before}{text}"));
        if page.control_text(node) != before {
            self.restyle(page);
            out.relayout = true;
            out.merge(self.dispatch_event(page, node, "input", input_event_init("insertFromPaste", Some(&text), false)));
        }
        out
    }
}
