//! Text from an on-screen keyboard. It composes a word in place, replaces it
//! with a suggestion and deletes around the caret; the page hears of it with
//! the events other browsers send. What the keyboard is told of a field, its
//! kind and a little of the text around the caret, comes from here too.

use rabbithole_dom::{BoundaryPoint, ControlDirection, Document, DocumentWeak, NodeId};
use rabbithole_gfx::{Color, Rect};
use rabbithole_script::{EventDetail, EventInit};

use crate::field_menu::MenuField;
use crate::scripting::{input_event_init, EngineEnv, ScriptOutcome};
use crate::{ControlKind, Engine, Page};

/// The most text (UTF-16 units) the keyboard is told of on each side.
const AROUND: usize = 256;

/// What a field takes, for the keys to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextKind {
    #[default]
    Text,
    Password,
    Email,
    Url,
    Phone,
    Number,
    Decimal,
    Search,
    /// `inputmode=none`: the page has keys of its own.
    NoKeyboard,
}

/// The enter key (`enterkeyhint`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnterKey {
    #[default]
    NewLine,
    Done,
    Go,
    Next,
    Previous,
    Search,
    Send,
}

/// `autocapitalize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Capitals {
    #[default]
    Off,
    Sentences,
    Words,
    Characters,
}

/// The focused text field as the keyboard is told of it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextInput {
    pub kind: TextKind,
    pub multiline: bool,
    pub enter: EnterKey,
    pub capitals: Capitals,
    pub correct: bool,
    pub suggest: bool,
    pub readonly: bool,
    /// The text around the selection, never of a password.
    pub before: String,
    pub selected: String,
    pub after: String,
    /// `before` starts, `after` ends, where the text does.
    pub whole: (bool, bool),
    pub composing: bool,
}

/// An edit of the keyboard. Places are counted in UTF-16 units from the
/// start of the selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeEdit {
    /// The word being composed is now `text`.
    Compose { text: String, caret: i32 },
    /// `text` takes the place of the composed word, if any, for good.
    Commit { text: String, caret: i32 },
    /// The composed word stays as it is.
    Finish,
    /// The text there is composed again.
    Recompose { start: i32, end: i32 },
    /// Delete around the selection and the composed word.
    Delete { before: u32, after: u32 },
    Select { start: i32, end: i32 },
    /// On to the next field of the form.
    NextField,
}

/// What is drawn over the field that has the keyboard.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldMarks {
    /// The field, or the frame it is in.
    pub node: NodeId,
    pub caret: Option<Rect>,
    /// What is selected of a control. (The page paints the rest of a selection.)
    pub selected: Vec<Rect>,
    /// The line under the word being composed, in pieces.
    pub composed: Vec<Rect>,
    pub color: Color,
}

/// They hold until the layout changes (see `IncrementalState`) or what they are about does.
#[derive(Debug)]
pub(crate) struct KnownMarks {
    /// The field, the caret, where its selection starts and whether it is on the lower
    /// of two lines, the composed word, and the state of the document.
    about: (NodeId, BoundaryPoint, (usize, bool), Option<(NodeId, usize, usize)>, u64),
    marks: Option<FieldMarks>,
}

/// The word being composed.
#[derive(Debug, Clone)]
pub(crate) struct Composition {
    document: DocumentWeak,
    field: NodeId,
    /// The control, or the text node of an editable element, with the place in it.
    node: NodeId,
    start: usize,
    end: usize,
    text: String,
}

pub(crate) fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The byte at UTF-16 offset `at` of `text`, before a character it splits.
pub(crate) fn byte_at(text: &str, at: usize) -> usize {
    let mut seen = 0;
    for (byte, c) in text.char_indices() {
        if seen + c.len_utf16() > at {
            return byte;
        }
        seen += c.len_utf16();
    }
    text.len()
}

fn tail(text: &str, most: usize) -> &str {
    let all = units(text);
    if all <= most { text } else {
        let from = byte_at(text, all - most);
        // (A character split there is left out.)
        let from = if units(&text[from..]) > most { from + text[from..].chars().next().map_or(0, char::len_utf8) } else { from };
        &text[from..]
    }
}

fn moved(at: usize, by: i32) -> usize {
    (at as i64 + i64::from(by)).max(0) as usize
}

fn key(composing: bool) -> EventInit {
    EventInit { bubbles: true, cancelable: true, detail: Some(EventDetail::ImeKey { composing }) }
}

fn composition(data: &str) -> EventInit {
    EventInit { bubbles: true, cancelable: false, detail: Some(EventDetail::Composition { data: data.into() }) }
}

fn composed_input(data: &str) -> EventInit {
    let mut init = input_event_init("insertCompositionText", (!data.is_empty()).then_some(data), false);
    if let Some(EventDetail::Input { is_composing, .. }) = &mut init.detail {
        *is_composing = true;
    }
    init
}

/// The value of an attribute that holds for what is inside, too.
fn inherited<'a>(doc: &'a Document, node: NodeId, name: &str) -> Option<&'a str> {
    let mut at = Some(node);
    while let Some(n) = at {
        if let Some(value) = doc.attr(n, name) {
            return Some(value);
        }
        at = doc.parent(n);
    }
    None
}

impl Page {
    /// The document in the frame `node`, when it is of this process.
    fn document_in(&self, node: NodeId) -> Option<&Page> {
        self.frames.children.iter().find(|c| c.node == node)?.page.as_deref()
    }

    /// The field the keyboard writes in: the focused control, or the editable
    /// element around the focus.
    pub(crate) fn ime_field(&self) -> Option<NodeId> {
        let doc = &self.doc;
        let focused = self.state.focused.filter(|&n| doc.is_connected(n) && !doc.is_inert(n));
        if let Some(control) = focused.filter(|&n| matches!(doc.tag(n), Some("input" | "textarea" | "select" | "button"))) {
            return self.takes_text(control).then_some(control);
        }
        match focused {
            Some(node) => doc.editing_host(node),
            // (A document in design mode is edited without a focused element.)
            None => doc.selection().and_then(|s| doc.editing_host(s.focus().node)).filter(|&host| doc.html_element() == Some(host) && !doc.is_inert(host)),
        }
    }

    pub(crate) fn is_control(&self, field: NodeId) -> bool {
        matches!(self.doc.tag(field), Some("input" | "textarea"))
    }

    fn is_open(&self, field: NodeId) -> bool {
        !self.is_control(field) || self.doc.attr(field, "readonly").is_none()
    }

    /// Where the selection of `field` is: the node with its text, and the
    /// offsets there. An editable element answers when both ends are in one text.
    fn ime_selection(&self, field: NodeId) -> Option<(NodeId, usize, usize)> {
        if self.is_control(field) {
            let s = self.doc.control_selection(field);
            return Some((field, s.start, s.end));
        }
        let s = self.doc.selection()?;
        (s.start.node == s.end.node && self.doc.is_text(s.start.node) && self.doc.editing_host(s.start.node) == Some(field))
            .then_some((s.start.node, s.start.offset, s.end.offset))
    }

    fn ime_text(&self, node: NodeId) -> String {
        if self.is_control(node) { self.control_text(node) } else { self.doc.text(node).unwrap_or("").to_string() }
    }

    /// The composed word, as long as the page left it and the caret alone.
    fn composition(&self) -> Option<&Composition> {
        let c = self.pointer.composition.as_ref()?;
        if !c.document.is_for(&self.doc) || !self.doc.is_connected(c.node) || self.ime_field() != Some(c.field) {
            return None;
        }
        let text = self.ime_text(c.node);
        let kept = text.get(byte_at(&text, c.start)..byte_at(&text, c.end)) == Some(c.text.as_str());
        let (node, start, end) = self.ime_selection(c.field)?;
        (kept && node == c.node && start >= c.start && end <= c.end).then_some(c)
    }

    /// The focus leaves `node`: what was composed there, for `compositionend`.
    pub(crate) fn take_composition(&mut self, node: NodeId) -> Option<String> {
        let c = self.pointer.composition.as_ref()?;
        if !c.document.is_for(&self.doc) || c.field != node && self.doc.editing_host(node) != Some(c.field) {
            return None;
        }
        self.pointer.composition.take().map(|c| c.text)
    }

    fn enter_key(&self, field: NodeId, multiline: bool) -> EnterKey {
        match self.doc.attr(field, "enterkeyhint").map(str::to_ascii_lowercase).as_deref() {
            Some("enter") => return EnterKey::NewLine,
            Some("done") => return EnterKey::Done,
            Some("go") => return EnterKey::Go,
            Some("next") => return EnterKey::Next,
            Some("previous") => return EnterKey::Previous,
            Some("search") => return EnterKey::Search,
            Some("send") => return EnterKey::Send,
            _ if multiline => return EnterKey::NewLine,
            _ => {}
        }
        if self.doc.attr(field, "type").is_some_and(|t| t.eq_ignore_ascii_case("search")) {
            return EnterKey::Search;
        }
        if self.next_text_field(field).is_some() { EnterKey::Next } else { EnterKey::Go }
    }

    /// The field after `field` in its form, or among those without one, which
    /// "Next" goes to.
    fn next_text_field(&self, field: NodeId) -> Option<NodeId> {
        let form = self.form_of(field);
        let mut after = self.doc.descendants(self.doc.html_element()?).skip_while(|&n| n != field);
        after.next();
        after.find(|&n| matches!(self.doc.tag(n), Some("input" | "textarea")) && self.takes_text(n)
            && self.form_of(n) == form && self.is_open(n) && self.rect_of(n).is_some_and(|r| !r.is_empty()))
    }

    fn text_input(&self, field: NodeId) -> TextInput {
        let doc = &self.doc;
        let control = self.is_control(field);
        let kind = if control { self.control_kind(field) } else { ControlKind::TextArea };
        let secret = kind == ControlKind::Password;
        let ty = doc.attr(field, "type").unwrap_or("").to_ascii_lowercase();
        let own = match ty.as_str() {
            _ if !control || kind == ControlKind::TextArea => TextKind::Text,
            "password" => TextKind::Password,
            "email" => TextKind::Email,
            "url" => TextKind::Url,
            "tel" => TextKind::Phone,
            "number" => TextKind::Decimal,
            "search" => TextKind::Search,
            _ => TextKind::Text,
        };
        let mode = match doc.attr(field, "inputmode").map(str::to_ascii_lowercase).as_deref() {
            Some("none") => Some(TextKind::NoKeyboard),
            _ if secret => None,
            Some("text") => Some(TextKind::Text),
            Some("tel") => Some(TextKind::Phone),
            Some("url") => Some(TextKind::Url),
            Some("email") => Some(TextKind::Email),
            Some("numeric") => Some(TextKind::Number),
            Some("decimal") => Some(TextKind::Decimal),
            Some("search") => Some(TextKind::Search),
            _ => None,
        };
        let multiline = kind == ControlKind::TextArea;
        let off = |name: &str| inherited(doc, field, name).is_some_and(|v| v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false"));
        let prose = !secret && !matches!(ty.as_str(), "email" | "url") || !control;
        let capitals = match inherited(doc, field, "autocapitalize").filter(|_| prose).map(str::to_ascii_lowercase).as_deref() {
            Some("off" | "none") => Capitals::Off,
            Some("words") => Capitals::Words,
            Some("characters") => Capitals::Characters,
            _ if prose => Capitals::Sentences,
            _ => Capitals::Off,
        };
        let mut input = TextInput {
            kind: mode.unwrap_or(own),
            multiline,
            enter: self.enter_key(field, multiline),
            capitals,
            correct: prose && !off("autocorrect"),
            suggest: !secret && !off("spellcheck"),
            readonly: !self.is_open(field),
            whole: (true, true),
            composing: self.composition().is_some(),
            ..TextInput::default()
        };
        if secret {
            return input;
        }
        if let Some((node, start, end)) = self.ime_selection(field) {
            let text = self.ime_text(node);
            let (a, b) = (byte_at(&text, start), byte_at(&text, end));
            input.before = tail(&text[..a], AROUND).to_string();
            input.after = text[b..][..byte_at(&text[b..], AROUND)].to_string();
            input.whole = (input.before.len() == a, input.after.len() == text.len() - b);
            // (A long one is said to be shorter: it is only replaced.)
            input.selected = text[a..b][..byte_at(&text[a..b], AROUND)].to_string();
        }
        input
    }

    /// The marks of the focused field of this document.
    fn own_marks(&self) -> Option<FieldMarks> {
        let field = self.ime_field()?;
        let control = self.is_control(field);
        let point = self.caret_point(field)?;
        let anchor = if control {
            let s = self.doc.control_selection(field);
            if point.offset == s.end { s.start } else { s.end }
        } else { 0 };
        let composed = self.composition().map(|c| (c.node, c.start, c.end));
        let about = (field, point, (anchor, self.caret_is_below(point)), composed, self.doc.epoch());
        if let Some(known) = self.incr.field_marks.borrow().as_ref().filter(|known| known.about == about) {
            return known.marks.clone();
        }
        let marks = self.find_marks(field, control, point, anchor, composed);
        self.incr.field_marks.replace(Some(KnownMarks { about, marks: marks.clone() }));
        marks
    }

    /// The end of the selection of `field` that moves.
    fn caret_point(&self, field: NodeId) -> Option<BoundaryPoint> {
        if !self.is_control(field) { return Some(self.doc.selection()?.focus()); }
        let s = self.doc.control_selection(field);
        Some(BoundaryPoint { node: field, offset: if s.direction == rabbithole_dom::ControlDirection::Backward { s.start } else { s.end } })
    }

    /// The caret, also where a box that scrolls hides it, and the innermost node it is in.
    pub(crate) fn caret_in_layout(&self) -> Option<(NodeId, Rect)> {
        let field = self.ime_field()?;
        let point = self.caret_point(field)?;
        let caret = if !self.is_control(field) {
            self.host_caret(field, point)
        } else if self.control_kind(field) == ControlKind::TextArea {
            self.textarea_caret(&self.fonts, field, byte_at(&self.control_text(field), point.offset))
        } else {
            self.control_caret(field, point.offset, self.rect_of(field)?)
        };
        Some((point.node, caret?))
    }

    fn find_marks(&self, field: NodeId, control: bool, point: BoundaryPoint, anchor: usize, composed: Option<(NodeId, usize, usize)>) -> Option<FieldMarks> {
        let shown = self.rect_of(field)?;
        let color = self.styles.get(field)?.color;
        let mut caret = if control { self.control_caret(field, point.offset, shown) } else { self.host_caret(field, point) };
        // Text that runs to the left begins at the right edge, and nothing
        // shows beyond that of the page or of its frame.
        let edge = self.page_scroll.0 + self.viewport.width;
        if let Some(r) = caret.as_mut().filter(|r| r.x <= edge + 0.5 && r.right() > edge) {
            r.x = edge - r.w;
        }
        let words = composed.map_or_else(Vec::new, |(node, start, end)| if control { self.control_boxes(field, start, end, shown) } else { self.text_boxes(node, start, end) });
        // As Chrome: a thin line at the foot of the text, a little shorter than it.
        let composed = words.into_iter().map(|r| Rect::new(r.x + 1.0, r.bottom() - 1.0, (r.w - 2.0).max(1.0), 1.0)).collect();
        let selected = if control && anchor != point.offset {
            self.control_boxes(field, anchor.min(point.offset), anchor.max(point.offset), shown)
        } else { Vec::new() };
        Some(FieldMarks { node: field, caret, selected, composed, color })
    }

    fn control_caret(&self, field: NodeId, at: usize, shown: Rect) -> Option<Rect> {
        let at = byte_at(&self.control_text(field), at);
        let r = if self.control_kind(field) == ControlKind::TextArea {
            self.textarea_caret(&self.fonts, field, at)?
        } else {
            let pad = 3.0f32.min(shown.h / 4.0);
            Rect::new(shown.x + self.caret_x(&self.fonts, field, at).unwrap_or(4.0), shown.y + pad, 1.0, shown.h - 2.0 * pad)
        };
        Some(Rect { w: 1.0, ..r }.intersect(&shown)).filter(|r| !r.is_empty())
    }

    /// The boxes of the text of a control from `start` to `end`, as far as they show.
    fn control_boxes(&self, field: NodeId, start: usize, end: usize, shown: Rect) -> Vec<Rect> {
        let text = self.control_text(field);
        let (a, b) = (byte_at(&text, start), byte_at(&text, end));
        let boxes = if self.control_kind(field) == ControlKind::TextArea {
            self.textarea_selection(&self.fonts, field, a, b)
        } else {
            let size = self.styles.get(field).map_or(16.0, |s| s.font_size);
            let h = (size * 1.3).min(shown.h);
            self.control_spans(&self.fonts, field, a, b).into_iter().map(|(x0, x1)| Rect::new(shown.x + x0, shown.y + (shown.h - h) / 2.0, x1 - x0, h)).collect()
        };
        boxes.into_iter().map(|r| r.intersect(&shown)).filter(|r| !r.is_empty()).collect()
    }

    fn host_caret(&self, field: NodeId, point: BoundaryPoint) -> Option<Rect> {
        self.doc.editing_host(point.node).filter(|&host| host == field)?;
        self.point_box(point, self.caret_is_below(point)).or_else(|| {
            // An empty line: at the start of its block.
            let near = self.doc.children(point.node).nth(point.offset).filter(|&n| self.rect_of(n).is_some_and(|r| r.h > 0.0));
            let node = near.unwrap_or(if self.doc.is_text(point.node) { self.doc.parent(point.node)? } else { point.node });
            let (r, style) = (self.rect_of(node)?, self.styles.get(node).or_else(|| self.styles.get(field))?);
            let line = style.font_size * 1.2;
            let edge = if node == field { (style.border_width.left + 2.0, style.border_width.top + 2.0) } else { (0.0, 0.0) };
            Some(Rect::new(r.x + edge.0, r.y + edge.1, 1.0, line.min(r.h.max(line))))
        })
    }
}

impl Engine {
    /// The field that has the keyboard, in a frame of this process or not.
    pub fn text_field(&self, page: &Page) -> Option<(MenuField, TextInput)> {
        if let Some(node) = self.keyboard_frame(page) {
            return self.text_field(page.document_in(node)?);
        }
        let field = page.ime_field()?;
        Some((MenuField::of(page, field), page.text_input(field)))
    }

    /// Its caret and the word composed in it (document CSS px of `page`), as
    /// far as they show.
    pub fn field_marks(&self, page: &Page) -> Option<FieldMarks> {
        let Some(node) = self.keyboard_frame(page) else { return page.own_marks() };
        let child = page.document_in(node)?;
        let (marks, frame) = (self.field_marks(child)?, page.frame_content_rect(node)?);
        let place = |r: Rect| Some(r.translate(frame.x - child.page_scroll.0, frame.y - child.page_scroll.1).intersect(&frame)).filter(|r| !r.is_empty());
        Some(FieldMarks { node, caret: marks.caret.and_then(place), selected: marks.selected.into_iter().filter_map(place).collect(), composed: marks.composed.into_iter().filter_map(place).collect(), ..marks })
    }

    /// The marks of a field of `page` itself, not of one in a frame of it.
    pub(crate) fn own_field_marks(&self, page: &Page) -> Option<FieldMarks> {
        if self.keyboard_frame(page).is_some() { return None; }
        page.own_marks()
    }

    /// The marks the embedder draws over `page`: all, or those the engine does
    /// not draw itself (see [`Engine::frame_caret`]). `None` when none shows.
    pub fn root_marks(&self, page: &Page) -> Option<FieldMarks> {
        let marks = if self.frame_caret.is_some() { self.own_field_marks(page) } else { self.field_marks(page) };
        marks.filter(|m| m.caret.is_some() || !m.composed.is_empty())
    }

    /// Its caret, and the field or the frame of `page` it is in.
    pub fn text_caret(&self, page: &Page) -> Option<(NodeId, Rect)> {
        self.field_marks(page).and_then(|marks| Some((marks.node, marks.caret?)))
    }

    /// Is a word being composed?
    pub fn is_composing(&self, page: &Page) -> bool {
        match self.keyboard_frame(page) {
            Some(node) => page.document_in(node).is_some_and(|child| self.is_composing(child)),
            None => page.composition().is_some(),
        }
    }

    /// Make an edit of the keyboard in the field that has it.
    pub fn ime_edit(&self, page: &mut Page, edit: &ImeEdit) -> ScriptOutcome {
        if let Some(node) = self.keyboard_frame(page) {
            return self.in_child(page, node, |child| self.ime_edit(child, edit)).unwrap_or_default();
        }
        self.sync_page_focus(page);
        let mut out = ScriptOutcome::default();
        let Some(field) = page.ime_field() else { return out };
        if *edit == ImeEdit::NextField {
            return page.next_text_field(field).map_or(out, |next| self.focus_element(page, Some(next)));
        }
        let mut hand = Hand { engine: self, document: page.doc.weak_identity(), field, page, out: &mut out };
        match edit {
            ImeEdit::Compose { text, caret } => hand.write(text, *caret, false),
            ImeEdit::Commit { text, caret } => hand.write(text, *caret, true),
            ImeEdit::Finish => hand.finish(),
            ImeEdit::Recompose { start, end } => hand.recompose(*start, *end),
            ImeEdit::Delete { before, after } => hand.delete(*before as usize, *after as usize),
            ImeEdit::Select { start, end } => hand.select(*start, *end),
            ImeEdit::NextField => {}
        }
        out
    }
}

/// The keyboard at work in one field.
struct Hand<'a> {
    engine: &'a Engine,
    document: DocumentWeak,
    field: NodeId,
    page: &'a mut Page,
    out: &'a mut ScriptOutcome,
}

impl Hand<'_> {
    /// Tell the page. False: the field is no longer the one written in.
    fn tell(&mut self, event: &str, init: EventInit) -> (bool, bool) {
        let target = self.page.state.focused.filter(|&n| self.page.doc.is_connected(n)).unwrap_or(self.field);
        let told = self.engine.dispatch_event(self.page, target, event, init);
        let cancelled = told.default_prevented;
        self.out.merge(told);
        (self.here(), cancelled)
    }

    fn here(&self) -> bool {
        self.out.navigation.is_none() && self.document.is_for(&self.page.doc) && self.page.ime_field() == Some(self.field) && self.page.is_open(self.field)
    }

    fn composing(&mut self) -> Option<Composition> {
        let live = self.page.composition().cloned();
        if live.is_none() {
            self.page.pointer.composition = None;
        }
        live
    }

    /// The end of a key: the page hears it even if the field is gone.
    fn key_up(&mut self) {
        if self.document.is_for(&self.page.doc) && self.out.navigation.is_none() {
            let composing = self.composing().is_some();
            self.tell("keyup", key(composing));
        }
    }

    fn write(&mut self, text: &str, caret: i32, commit: bool) {
        if !self.here() {
            return;
        }
        let text = if self.page.control_kind(self.field) == ControlKind::TextArea || !self.page.is_control(self.field) { text.replace('\r', "") } else { text.replace(['\r', '\n'], "") };
        let old = self.composing();
        if old.is_none() && text.is_empty() {
            return;
        }
        if self.tell("keydown", key(old.is_some())).0 {
            if commit && old.is_none() {
                self.insert(&text, caret);
            } else {
                self.compose(old, &text, caret, commit);
            }
        }
        self.key_up();
    }

    /// Text that was not composed.
    fn insert(&mut self, text: &str, caret: i32) {
        let (here, cancelled) = self.tell("beforeinput", input_event_init("insertText", Some(text), true));
        if !here || cancelled {
            return;
        }
        let room = self.room(0);
        let text = &text[..byte_at(text, room)];
        if self.replace(None, text) {
            self.place_caret(units(text), caret);
            self.noted("insertText", text);
        }
    }

    fn compose(&mut self, old: Option<Composition>, text: &str, caret: i32, commit: bool) {
        if old.is_none() && !self.tell("compositionstart", composition("")).0 {
            return;
        }
        if !self.tell("compositionupdate", composition(text)).0 || !self.tell("beforeinput", composed_input(text)).0 {
            return;
        }
        // A listener that changed the text meanwhile keeps what it wrote.
        let place = match old {
            Some(_) => match self.composing() {
                Some(c) => Some((c.node, c.start, c.end)),
                None => return,
            },
            None => None,
        };
        if !self.replace(place, text) {
            return;
        }
        let long = units(text);
        let start = self.page.ime_selection(self.field).and_then(|(node, _, end)| Some((node, end.checked_sub(long)?)));
        self.page.pointer.composition = start.map(|(node, start)| Composition {
            document: self.document.clone(), field: self.field, node, start, end: start + long, text: text.to_string(),
        });
        self.place_caret(long, caret);
        let mut init = composed_input(text);
        if let Some(EventDetail::Input { data, .. }) = &mut init.detail {
            *data = Some(text.to_string()).filter(|t| !t.is_empty());
        }
        self.page.doc.note_user_entry(self.field);
        self.tell("input", init);
        if (commit || text.is_empty()) && self.composing().is_some() {
            self.finish();
        }
    }

    fn finish(&mut self) {
        let Some(c) = self.composing() else { return };
        self.page.pointer.composition = None;
        self.tell("compositionend", composition(&c.text));
        // While it was composed it could be longer than the field allows.
        if self.here() && self.page.is_control(self.field) {
            let value = self.page.control_text(self.field);
            let over = self.page.max_length(self.field).map_or(0, |max| units(&value).saturating_sub(max)).min(units(&c.text));
            if over > 0 && value.get(byte_at(&value, c.start)..byte_at(&value, c.end)) == Some(c.text.as_str()) && self.replace(Some((c.node, c.end - over, c.end)), "") {
                self.noted("insertCompositionText", "");
            }
        }
    }

    fn recompose(&mut self, start: i32, end: i32) {
        if !self.here() {
            return;
        }
        let Some((node, from, _)) = self.page.ime_selection(self.field) else { return };
        let (start, end) = (moved(from, start.min(end)), moved(from, start.max(end)));
        let text = self.page.ime_text(node);
        let text = text[byte_at(&text, start)..byte_at(&text, end)].to_string();
        let end = start + units(&text);
        if let Some(old) = self.composing() {
            if (old.start, old.end) == (start, end) {
                return;
            }
            self.finish();
            if !self.here() {
                return;
            }
        }
        if text.is_empty() {
            return;
        }
        self.page.pointer.composition = Some(Composition { document: self.document.clone(), field: self.field, node, start, end, text: text.clone() });
        if self.composing().is_some() && self.tell("compositionstart", composition("")).0 {
            self.tell("compositionupdate", composition(&text));
        }
    }

    fn delete(&mut self, before: usize, after: usize) {
        if !self.here() || before + after == 0 {
            return;
        }
        let composed = self.composing();
        if self.tell("keydown", key(composed.is_some())).0 {
            let kind = if before > 0 { "deleteContentBackward" } else { "deleteContentForward" };
            let (here, cancelled) = self.tell("beforeinput", input_event_init(kind, None, true));
            if here && !cancelled {
                let composed = self.composing();
                if self.delete_around(composed, before, after) {
                    self.noted(kind, "");
                }
            }
        }
        self.key_up();
    }

    fn delete_around(&mut self, composed: Option<Composition>, before: usize, after: usize) -> bool {
        let Some((node, start, end)) = self.page.ime_selection(self.field) else { return self.delete_structure(before, after) };
        let (from, to) = composed.as_ref().map_or((start, end), |c| (start.min(c.start), end.max(c.end)));
        let long = units(&self.page.ime_text(node));
        if !self.page.is_control(self.field) && (before > from || to + after > long) {
            // Past the text: lines join, elements go.
            return self.delete_structure(before, after);
        }
        let (before, after) = (before.min(from), after.min(long - to));
        let mut changed = false;
        if after > 0 {
            changed |= self.replace(Some((node, to, to + after)), "");
        }
        if before > 0 {
            changed |= self.replace(Some((node, from - before, from)), "");
        }
        if changed && self.page.doc.is_connected(node) {
            self.set_selection(node, start - before, end - before);
            if let Some(c) = self.page.pointer.composition.as_mut() {
                c.start -= before;
                c.end -= before;
            }
        }
        changed
    }

    fn delete_structure(&mut self, before: usize, after: usize) -> bool {
        let mut changed = false;
        for (command, times) in [("forwarddelete", after), ("delete", before)] {
            for _ in 0..times.min(AROUND) {
                changed |= self.command(command, "");
            }
        }
        changed
    }

    fn select(&mut self, start: i32, end: i32) {
        let Some((node, from, _)) = self.page.ime_selection(self.field) else { return };
        let long = units(&self.page.ime_text(node));
        let (start, end) = (moved(from, start).min(long), moved(from, end).min(long));
        self.set_selection(node, start.min(end), start.max(end));
    }

    fn set_selection(&mut self, node: NodeId, start: usize, end: usize) {
        if self.page.is_control(self.field) {
            self.page.doc.set_control_selection(self.field, start, end, ControlDirection::None);
            self.out.relayout = true;
        } else {
            let long = units(&self.page.ime_text(node));
            let point = |offset: usize| BoundaryPoint { node, offset: offset.min(long) };
            self.engine.change_document_selection(self.page, self.out, |doc| doc.set_selection(point(start), point(end)));
        }
    }

    /// The caret, behind a text of `long` units, goes where the keyboard says:
    /// from 1 on after the text, up to 0 before it.
    fn place_caret(&mut self, long: usize, caret: i32) {
        if caret == 1 {
            return;
        }
        let Some((node, _, end)) = self.page.ime_selection(self.field) else { return };
        let at = if caret > 0 { moved(end, caret - 1) } else { moved(end.saturating_sub(long), caret) };
        self.set_selection(node, at, at);
    }

    /// How many units still fit when `gone` of them are replaced with the selection.
    fn room(&self, gone: usize) -> usize {
        let field = self.field;
        let Some(max) = self.page.max_length(field).filter(|_| self.page.is_control(field)) else { return usize::MAX };
        let s = self.page.doc.control_selection(field);
        max.saturating_sub(units(&self.page.control_text(field)).saturating_sub(gone + s.end - s.start))
    }

    /// The page hears that the text changed.
    fn noted(&mut self, kind: &str, data: &str) {
        self.page.doc.note_user_entry(self.field);
        self.tell("input", input_event_init(kind, Some(data).filter(|d| !d.is_empty()), false));
    }

    /// Put `text` in the place of what is there, or of the selection. The
    /// caret ends behind it. Only what differs is touched.
    fn replace(&mut self, place: Option<(NodeId, usize, usize)>, text: &str) -> bool {
        let field = self.field;
        if self.page.is_control(field) {
            let s = self.page.doc.control_selection(field);
            let (start, end) = place.map_or((s.start, s.end), |p| (p.1, p.2));
            let value = self.page.control_text(field);
            let new = format!("{}{text}{}", &value[..byte_at(&value, start)], &value[byte_at(&value, end)..]);
            let page = &mut *self.page;
            let owner = page.doc.supports_control_selection(field) && page.doc.begin_edit(field, true);
            page.set_control_text(field, &new);
            let at = start + units(text);
            page.doc.set_control_selection(field, at, at, ControlDirection::None);
            if owner {
                page.doc.end_edit();
            }
            self.engine.restyle(page);
            self.out.relayout = true;
            return true;
        }
        let Some((node, start, end)) = place else { return !text.is_empty() && self.command("inserttext", text) };
        let old = self.page.ime_text(node);
        let old = &old[byte_at(&old, start)..byte_at(&old, end)];
        let same: usize = old.chars().zip(text.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf16()).sum();
        let rest = &text[byte_at(text, same)..];
        let point = |offset| BoundaryPoint { node, offset };
        self.engine.change_document_selection(self.page, self.out, |doc| doc.set_selection(point(start + same), point(end)));
        if !self.here() {
            return false;
        }
        if rest.is_empty() { start + same == end || self.command("delete", "") } else { self.command("inserttext", rest) }
    }

    /// A command of the editable element, without events of its own.
    fn command(&mut self, command: &str, text: &str) -> bool {
        let engine = self.engine;
        engine.ensure_script_host(self.page);
        let Some(mut host) = self.page.script.host.take() else { return false };
        let changed = {
            let mut env = EngineEnv { engine, page: self.page };
            host.realm().begin_task();
            let changed = host.user_edit(&mut env, self.field, command, text);
            host.realm().set_deadline(None);
            changed
        };
        self.page.script.host = Some(host);
        self.out.merge(engine.settle(self.page, false));
        changed
    }
}
