//! The on-screen keyboard and the field it writes in: one of the browser's
//! own, the page's, or one of a frame, each told of by its own document. The
//! keyboard edits a text of its own (`TextInputView.java`); its edits go to
//! that field, and what the field makes of them comes back.

use std::time::{Duration, Instant};

use rabbithole_engine::ime::{Capitals, EnterKey, ImeEdit, TextInput, TextKind};
use rabbithole_engine::Modifiers;

use super::content::{KeyInput, ToContent};
use super::embedded::FieldFrame;
use super::input::TextBuffer;
use super::{App, UiFocus};

/// Where the field is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Place {
    /// One of the browser's own; `true`: its second one (the password).
    Browser(UiFocus, bool),
    Page { tab: u64, epoch: u64 },
    Frame { tab: u64, epoch: u64, frame: FieldFrame },
}

#[derive(Debug, Clone, PartialEq)]
struct Target {
    place: Place,
    field: u64,
    input: TextInput,
    /// The edits `input` includes: as in `FieldText`.
    seen: (u64, u32),
}

#[derive(Default)]
pub(super) struct Ime {
    /// Another number whenever the keyboard starts on a field or on another kind of keys.
    session: u64,
    target: Option<Target>,
    /// In a field of the browser: the composed bytes, and the edits made.
    pub(super) composed: Option<(usize, usize)>,
    n: u32,
    pub(super) shown: bool,
    /// The press the keyboard came up for.
    press: Option<Instant>,
}

/// What the system's keyboard has to do.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Order {
    Start { session: u64, keys: Keys, input: TextInput },
    /// The text as of the `n`th edit of the session.
    Text { session: u64, n: u32, input: TextInput },
    Stop,
    Show,
    Hide,
}

/// `EditorInfo.inputType` and `imeOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Keys {
    pub kind: i32,
    pub options: i32,
}

/// `private`: the keyboard learns nothing from what is written.
fn keys(i: &TextInput, private: bool) -> Keys {
    const NO_SUGGESTIONS: i32 = 0x8_0000;
    let mut kind = match i.kind {
        TextKind::Text | TextKind::Search | TextKind::NoKeyboard => 0xa1,
        TextKind::Password => 0xe1 | NO_SUGGESTIONS,
        TextKind::Email => 0xd1,
        TextKind::Url => 0x11,
        TextKind::Phone => 0x3,
        TextKind::Number => 0x2,
        // (With a sign.)
        TextKind::Decimal => 0x3002,
    };
    if kind & 0xf == 1 && i.kind != TextKind::Password {
        kind |= match i.capitals { Capitals::Off => 0, Capitals::Characters => 0x1000, Capitals::Words => 0x2000, Capitals::Sentences => 0x4000 };
        if i.correct { kind |= 0x8000; }
        if !i.suggest { kind |= NO_SUGGESTIONS; }
        if i.multiline { kind |= 0x2_0000; }
    }
    // No screen of its own in landscape.
    let mut options = 0x0200_0000 | 0x1000_0000;
    options |= match i.enter {
        EnterKey::NewLine => 0x4000_0000 | 1,
        EnterKey::Go => 2,
        EnterKey::Search => 3,
        EnterKey::Send => 4,
        EnterKey::Next => 5,
        EnterKey::Done => 6,
        EnterKey::Previous => 7,
    };
    if private || i.kind == TextKind::Password { options |= 0x0100_0000; }
    Keys { kind, options }
}

impl Ime {
    /// The field that has the keyboard is now `target`. `press`: the user has
    /// just pressed something, which is what brings the keyboard up, once, or
    /// again if the focus only passed through a field.
    fn follow(&mut self, target: Option<Target>, press: Option<Instant>, private: bool) -> Vec<Order> {
        let mut orders = Vec::new();
        let Some(target) = target else {
            if self.target.take().is_some() { orders.push(Order::Stop); }
            if std::mem::take(&mut self.shown) { orders.push(Order::Hide); }
            return orders;
        };
        let wants = !target.input.readonly && target.input.kind != TextKind::NoKeyboard;
        let same = self.target.as_ref().is_some_and(|old| (old.place, old.field) == (target.place, target.field)
            && keys(&old.input, private) == keys(&target.input, private) && old.input.readonly == target.input.readonly
            && (old.input.kind == TextKind::NoKeyboard) == (target.input.kind == TextKind::NoKeyboard));
        if !same {
            self.session += 1;
            (self.n, self.composed) = (0, None);
            orders.push(if wants { Order::Start { session: self.session, keys: keys(&target.input, private), input: target.input.clone() } } else { Order::Stop });
        } else if wants && self.target.as_ref().is_none_or(|old| old.input != target.input || old.seen != target.seen) {
            let n = if matches!(target.place, Place::Browser(..)) { self.n } else if target.seen.0 == self.session { target.seen.1 } else { 0 };
            orders.push(Order::Text { session: self.session, n, input: target.input.clone() });
        }
        self.target = Some(target);
        if wants && press.is_some() && (!self.shown || self.press != press) {
            (self.shown, self.press) = (true, press);
            orders.push(Order::Show);
        } else if !wants && std::mem::take(&mut self.shown) {
            orders.push(Order::Hide);
        }
        orders
    }
}

/// The most of a text the system is told of, whatever a page says.
fn short(input: &mut TextInput) {
    const MOST: usize = 1024;
    if input.before.chars().count() > MOST || input.after.chars().count() > MOST || input.selected.chars().count() > MOST {
        (input.before, input.selected, input.after) = Default::default();
    }
    if input.kind == TextKind::Password {
        (input.before, input.selected, input.after) = Default::default();
    }
}

/// A field of the browser: `hidden` bytes at its end (a completion nobody
/// typed) are not told of.
fn of_buffer(b: &TextBuffer, end: usize, composing: bool) -> TextInput {
    let (from, to) = b.selection().filter(|s| s.0 < end).unwrap_or((b.caret.min(end), b.caret.min(end)));
    let all = |s: &str| s.chars().count() <= 256;
    let before: String = { let mut c: Vec<char> = b.text[..from].chars().rev().take(256).collect(); c.reverse(); c.into_iter().collect() };
    let after: String = b.text[to..end].chars().take(256).collect();
    TextInput {
        whole: (all(&b.text[..from]), all(&b.text[to..end])),
        before, after,
        selected: b.text[from..to].chars().take(256).collect(),
        suggest: true,
        composing,
        ..Default::default()
    }
}

fn byte_after(text: &str, from: usize, by: i64) -> usize {
    let mut at = from;
    let mut left = by.unsigned_abs() as usize;
    while left > 0 {
        let Some(c) = (if by > 0 { text[at..].chars().next() } else { text[..at].chars().next_back() }) else { break };
        at = if by > 0 { at + c.len_utf8() } else { at - c.len_utf8() };
        left = left.saturating_sub(c.len_utf16());
    }
    at
}

/// Make `edit` in a field of the browser. Returns whether text came at the caret.
fn edit_buffer(b: &mut TextBuffer, composed: &mut Option<(usize, usize)>, edit: &ImeEdit) -> bool {
    let valid = |(s, e): &(usize, usize)| s <= e && b.text.is_char_boundary(*s) && *e <= b.text.len() && b.text.is_char_boundary(*e);
    let old = composed.take().filter(valid);
    let (from, to) = b.selection().unwrap_or((b.caret, b.caret));
    match edit {
        ImeEdit::Compose { text, caret } | ImeEdit::Commit { text, caret } => {
            if let Some((s, e)) = old {
                (b.anchor, b.caret) = (Some(s), e);
            }
            let start = b.selection().map_or(b.caret, |s| s.0);
            b.delete_selection();
            b.insert(text, None);
            let end = b.caret;
            if matches!(edit, ImeEdit::Compose { .. }) && end > start { *composed = Some((start, end)); }
            let at = if *caret > 0 { byte_after(&b.text, end, i64::from(*caret) - 1) } else { byte_after(&b.text, start, i64::from(*caret)) };
            b.set_caret(at, false);
            return end > start && at == end;
        }
        ImeEdit::Finish => {}
        ImeEdit::Recompose { start, end } => {
            let (s, e) = (byte_after(&b.text, from, i64::from(*start)), byte_after(&b.text, from, i64::from(*end)));
            *composed = (s < e).then_some((s, e));
        }
        ImeEdit::Delete { before, after } => {
            let (s, e) = old.map_or((from, to), |o| (from.min(o.0), to.max(o.1)));
            let (a, z) = (byte_after(&b.text, s, -i64::from(*before)), byte_after(&b.text, e, i64::from(*after)));
            b.text.replace_range(e..z, "");
            b.text.replace_range(a..s, "");
            let gone = s - a;
            b.caret -= gone;
            b.anchor = b.anchor.map(|x| x - gone);
            *composed = old.map(|o| (o.0 - gone, o.1 - gone));
        }
        ImeEdit::Select { start, end } => {
            let (s, e) = (byte_after(&b.text, from, i64::from(*start)), byte_after(&b.text, from, i64::from(*end)));
            (b.anchor, b.caret) = ((s != e).then_some(s), e);
            *composed = old;
        }
        ImeEdit::NextField => {}
    }
    false
}

impl App {
    fn text_target(&self) -> Option<Target> {
        let composing = self.ime.composed.is_some();
        let browser = |second: bool, mut input: TextInput, kind: TextKind, enter: EnterKey| {
            (input.kind, input.enter) = (kind, enter);
            Some(Target { place: Place::Browser(self.ui_focus, second), field: 0, input, seen: (self.ime.session, self.ime.n) })
        };
        let whole = |b: &TextBuffer| of_buffer(b, b.text.len(), composing);
        let tab = self.tab()?;
        let mut target = match self.ui_focus {
            UiFocus::Url => {
                // The rest of the address the browser proposes was not typed.
                let end = self.url_inline.filter(|&at| at <= self.url_field.text.len() && self.url_field.selection() == Some((at, self.url_field.text.len()))).unwrap_or(self.url_field.text.len());
                browser(false, of_buffer(&self.url_field, end, composing), TextKind::Url, EnterKey::Go)
            }
            UiFocus::Find => browser(false, whole(&tab.find.field), TextKind::Text, EnterKey::Search),
            UiFocus::Console => browser(false, whole(&tab.console_input), TextKind::Url, EnterKey::Go),
            UiFocus::Prompt => browser(false, whole(&self.save_prompt.as_ref()?.field), TextKind::Text, EnterKey::Done),
            UiFocus::SignIn => {
                let d = self.sign_in()?;
                let (kind, enter) = if d.on_password { (TextKind::Password, EnterKey::Go) } else { (TextKind::Email, EnterKey::Next) };
                browser(d.on_password, whole(d.text()), kind, enter)
            }
            UiFocus::Page => {
                let epoch = tab.content.as_ref()?.epoch;
                let (place, text) = if tab.embeds.captures_keyboard() {
                    let (frame, text) = tab.embeds.text_field()?;
                    (Place::Frame { tab: tab.id, epoch, frame }, text)
                } else {
                    (Place::Page { tab: tab.id, epoch }, tab.text_field.as_deref()?)
                };
                Some(Target { place, field: text.field, input: text.input.clone(), seen: (text.session, text.n) })
            }
        }?;
        short(&mut target.input);
        Some(target)
    }

    /// Keep the system's keyboard in step with the field that has it.
    pub(super) fn follow_text_field(&mut self, press: Option<Instant>) -> Vec<Order> {
        let target = self.text_target().filter(|_| self.network_prompt.is_none());
        self.ime.follow(target, press, self.options.private)
    }

    /// The keyboard wrote, in its session `session`.
    pub(super) fn ime_edit(&mut self, session: u64, n: u32, edit: ImeEdit) {
        if session != self.ime.session { return; }
        let Some(target) = self.ime.target.as_ref() else { return };
        // (The keyboard may have moved to another field just now.)
        if self.text_target().is_none_or(|now| (now.place, now.field) != (target.place, target.field)) { return; }
        let field = target.field;
        let msg = ToContent::Ime { field, session, n, edit: edit.clone() };
        match target.place {
            Place::Browser(..) => {
                self.ime.n = n;
                self.edit_own_field(&edit);
            }
            Place::Page { .. } => {
                self.page_key = Some(Instant::now());
                self.send_active(msg);
            }
            Place::Frame { frame, .. } => {
                let Some(tab) = self.tab() else { return };
                let away = tab.embeds.away_y();
                tab.embeds.ime(frame, msg, tab.scroll);
                if let Some(y) = away {
                    let (x, height) = (tab.scroll.0, self.css_viewport().height);
                    self.set_scroll(x, y - height / 2.0);
                }
            }
        }
    }

    fn edit_own_field(&mut self, edit: &ImeEdit) {
        let mut composed = self.ime.composed.take();
        if self.ui_focus == UiFocus::Url && !matches!(edit, ImeEdit::Finish) && self.url_inline.take().is_some() {
            self.url_field.delete_selection();
        }
        let active = self.active;
        let next = *edit == ImeEdit::NextField;
        let typed = match self.ui_focus {
            UiFocus::Url => edit_buffer(&mut self.url_field, &mut composed, edit),
            UiFocus::Find => self.tabs.get_mut(active).is_some_and(|t| edit_buffer(&mut t.find.field, &mut composed, edit)),
            UiFocus::Console => self.tabs.get_mut(active).is_some_and(|t| {
                t.console_selected = None;
                edit_buffer(&mut t.console_input, &mut composed, edit)
            }),
            UiFocus::Prompt => self.save_prompt.as_mut().is_some_and(|p| edit_buffer(&mut p.field, &mut composed, edit)),
            UiFocus::SignIn if next => { self.sign_in_switch(None); false }
            UiFocus::SignIn if self.keys_held => false,
            UiFocus::SignIn => self.sign_in_dialog().is_some_and(|d| edit_buffer(d.field(), &mut composed, edit)),
            UiFocus::Page => false,
        };
        self.ime.composed = composed;
        if !matches!(edit, ImeEdit::Finish | ImeEdit::Recompose { .. } | ImeEdit::Select { .. }) {
            match self.ui_focus {
                UiFocus::Url => self.on_url_text_changed(typed),
                UiFocus::Find => self.refresh_find(),
                _ => {}
            }
        }
        self.request_redraw();
    }

    /// A key of the on-screen keyboard that is one, not a text.
    pub(super) fn ime_key(&mut self, session: u64, key: &str, mods: Modifiers, pressed: bool) {
        if session != self.ime.session { return; }
        if self.ui_focus == UiFocus::Page {
            if self.text_target().is_none() { return; }
            self.page_key = Some(Instant::now());
            self.send_active(ToContent::Key(KeyInput { key: key.into(), code: key.into(), mods, pressed, ..Default::default() }));
            return;
        }
        if !pressed { return; }
        self.ime.composed = None;
        match (key, self.ui_focus) {
            ("Enter", UiFocus::Url) => {
                self.accept_url_completion();
                self.submit_url_field();
            }
            ("Enter", UiFocus::Find) => self.find_step(1),
            ("Enter", UiFocus::Prompt) => self.answer_save_prompt(true),
            ("Enter", UiFocus::SignIn) => self.sign_in_enter(),
            ("Enter", UiFocus::Console) => self.console_key(&winit::keyboard::Key::Named(winit::keyboard::NamedKey::Enter), None, false, false),
            _ => {
                let step = |b: &mut TextBuffer| step_buffer(b, key, mods);
                let active = self.active;
                match self.ui_focus {
                    UiFocus::Url => {
                        self.url_inline = None;
                        step(&mut self.url_field);
                        if matches!(key, "Backspace" | "Delete") { self.on_url_text_changed(false) }
                    }
                    UiFocus::Find => { if let Some(t) = self.tabs.get_mut(active) { step(&mut t.find.field); } self.refresh_find() }
                    UiFocus::Console => if let Some(t) = self.tabs.get_mut(active) { step(&mut t.console_input) },
                    UiFocus::Prompt => if let Some(p) = self.save_prompt.as_mut() { step(&mut p.field) },
                    UiFocus::SignIn => if let Some(d) = self.sign_in_dialog() { step(d.field()) },
                    UiFocus::Page => {}
                }
            }
        }
        self.request_redraw();
    }
}

/// The name of a key of the system that writes nothing, and what is held with
/// it (`KeyEvent`'s codes and `META_` flags).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn system_key(code: i32, meta: i32) -> Option<(&'static str, Modifiers)> {
    let key = match code {
        19 => "ArrowUp",
        20 => "ArrowDown",
        21 => "ArrowLeft",
        22 => "ArrowRight",
        66 => "Enter",
        67 => "Backspace",
        92 => "PageUp",
        93 => "PageDown",
        112 => "Delete",
        122 => "Home",
        123 => "End",
        _ => return None,
    };
    let mods = if key.starts_with("Arrow") || matches!(code, 92 | 93 | 122 | 123) {
        Modifiers { shift: meta & 0x1 != 0, alt: meta & 0x2 != 0, ctrl: meta & 0x1000 != 0, meta: meta & 0x1_0000 != 0 }
    } else {
        Modifiers::default()
    };
    Some((key, mods))
}

/// One of those keys in a field of the browser, which has one line.
fn step_buffer(b: &mut TextBuffer, key: &str, mods: Modifiers) {
    match key {
        "Backspace" => b.backspace(false),
        "Delete" => b.delete(false),
        "ArrowLeft" => b.move_left(mods.shift, mods.ctrl),
        "ArrowRight" => b.move_right(mods.shift, mods.ctrl),
        "ArrowUp" | "Home" => b.home(mods.shift),
        "ArrowDown" | "End" => b.end(mods.shift),
        _ => {}
    }
}

/// How long after a press a field may still take the keyboard.
pub(super) const PRESS_COUNTS: Duration = Duration::from_millis(1500);

#[cfg(test)]
mod tests;
