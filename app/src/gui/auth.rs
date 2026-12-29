//! The browser's question for a user name and password (HTTP
//! authentication). It is drawn by the browser over the page area, where no
//! page can draw over it, and answered to the thread that talks to the
//! server: a renderer hears nothing of either.

use super::chrome::{self, baseline_in, draw_centered, draw_field, pal, FieldView, UI_FONT};
use super::input::TextBuffer;
use super::{App, UiFocus};
use crate::gui::content::{FromContent, Sink};
use rabbithole_engine::gfx::Rect;
use rabbithole_engine::net::{AuthPrompt, AuthQuestion, Credentials};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// A press or key meant for the page must not answer a dialog that has just
/// come up.
const GUARD: Duration = Duration::from_millis(500);
/// How long the server's answer waits for the user.
const PATIENCE: Duration = Duration::from_secs(600);
/// After this many refusals in a row the page may not ask again until the
/// user goes somewhere or reloads.
const REFUSALS: u8 = 2;
/// The same after this many questions that ended without an answer: a page
/// can ask, take it back and ask again without end.
const WITHDRAWN: u8 = 5;
/// Somebody who pressed a key in the page less than this ago is writing there.
const TYPING: Duration = Duration::from_secs(1);
/// Most questions of a tab that wait at the same time.
const MAX_OPEN: usize = 4;

/// What the network side tells the window. Never sent by a renderer.
#[derive(Debug, Clone)]
pub enum SignIn {
    Ask { token: u64, question: AuthQuestion, reply: Sender<Option<Credentials>> },
    /// Nobody waits for that answer any more.
    Gone(u64),
}

/// Asks in the window for one request of a tab.
pub(crate) struct Asker {
    pub tab: u64,
    pub epoch: u64,
    pub sink: Sink,
    /// The request was given up.
    pub gone: Box<dyn Fn() -> bool + Send + Sync>,
}

impl AuthPrompt for Asker {
    fn ask(&self, question: &AuthQuestion) -> Option<Credentials> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = channel();
        (self.sink)(self.tab, self.epoch, FromContent::SignIn(SignIn::Ask { token, question: question.clone(), reply }));
        let started = Instant::now();
        loop {
            match answer.recv_timeout(Duration::from_millis(200)) {
                Ok(answer) => return answer,
                // The tab closed, or went somewhere else.
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) if self.gone() || started.elapsed() > PATIENCE => {
                    (self.sink)(self.tab, self.epoch, FromContent::SignIn(SignIn::Gone(token)));
                    return None;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn tab(&self) -> u64 {
        self.tab
    }

    fn gone(&self) -> bool {
        (self.gone)()
    }
}

/// One question on show.
pub(crate) struct Dialog {
    token: u64,
    pub(super) question: AuthQuestion,
    reply: Sender<Option<Credentials>>,
    pub(super) user: TextBuffer,
    pub(super) password: TextBuffer,
    pub(super) on_password: bool,
    since: Instant,
}

/// The questions of a tab. Dropped with it, which answers them with a no.
#[derive(Default)]
pub(crate) struct SignIns {
    open: VecDeque<Dialog>,
    refused: u8,
    withdrawn: u8,
    /// A script loads an entry of the history again: not the user, whoever
    /// the entry says it was.
    by_script: bool,
}

impl SignIns {
    pub(super) fn current(&self) -> Option<&Dialog> {
        self.open.front()
    }

    /// The user goes somewhere: what waited is over, and pages may ask again.
    pub(super) fn reset(&mut self) {
        *self = SignIns::default();
    }

    /// Another load begins: its questions are still to come.
    pub(super) fn close(&mut self) {
        if !self.open.is_empty() {
            self.withdrawn = self.withdrawn.saturating_add(1);
        }
        self.open.clear();
    }

    /// The user goes through the history: pages may ask again.
    pub(super) fn forgive(&mut self) {
        (self.refused, self.withdrawn, self.by_script) = (0, 0, false);
    }

    /// How many questions were refused and taken back.
    pub(super) fn unanswered(&self) -> (u8, u8) {
        (self.refused, self.withdrawn)
    }

    /// A script went through it: what was `unanswered` still counts.
    pub(super) fn script_went(&mut self, unanswered: (u8, u8)) {
        ((self.refused, self.withdrawn), self.by_script) = (unanswered, true);
    }

    /// Nobody waits for that answer. True when it was the one on show.
    fn withdraw(&mut self, token: u64) -> bool {
        let Some(at) = self.open.iter().position(|d| d.token == token) else { return false };
        self.open.remove(at);
        self.withdrawn = self.withdrawn.saturating_add(1);
        if at == 0 { self.next_is_new(); }
        at == 0
    }

    /// The one in front has only now come up.
    fn next_is_new(&mut self) {
        if let Some(next) = self.open.front_mut() {
            next.since = Instant::now();
        }
    }

    /// Whether the question is put to the user.
    fn take(&mut self, token: u64, question: AuthQuestion, reply: Sender<Option<Credentials>>) -> bool {
        if question.by_user && !self.by_script {
            (self.refused, self.withdrawn) = (0, 0);
        }
        if self.refused >= REFUSALS || self.withdrawn >= WITHDRAWN || self.open.len() >= MAX_OPEN {
            let _ = reply.send(None);
            return false;
        }
        self.open.push_back(Dialog { token, question, reply, user: TextBuffer::default(), password: TextBuffer::default(), on_password: false, since: Instant::now() });
        true
    }

    fn finish(&mut self, accept: bool) {
        let Some(dialog) = self.open.pop_front() else { return };
        let answer = if accept { Credentials::new(&dialog.user.text, &dialog.password.text) } else { None };
        (self.refused, self.withdrawn) = if answer.is_some() { (0, 0) } else { (self.refused.saturating_add(1), self.withdrawn) };
        let _ = dialog.reply.send(answer);
        self.next_is_new();
    }
}

impl Dialog {
    #[cfg(any(test, target_os = "android"))]
    pub(super) fn text(&self) -> &TextBuffer {
        if self.on_password { &self.password } else { &self.user }
    }

    pub(super) fn field(&mut self) -> &mut TextBuffer {
        if self.on_password { &mut self.password } else { &mut self.user }
    }

    fn written(&self) -> bool {
        !self.user.text.is_empty() || !self.password.text.is_empty()
    }

    fn settled(&self) -> bool {
        self.since.elapsed() >= GUARD
    }

    fn title(&self) -> &'static str {
        if self.question.proxy { "Sign in to the proxy " } else { "Sign in to " }
    }

    fn notes(&self) -> Vec<&'static str> {
        let mut notes = Vec::new();
        if self.question.again {
            notes.push("That user name or password was not accepted.");
        }
        if !self.question.encrypted {
            notes.push("Not encrypted: others could read your password.");
        }
        notes
    }
}

/// Where the parts of the dialog are, in window pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Layout {
    /// What the browser covers: presses in it never reach the page.
    pub cover: Rect,
    pub panel: Rect,
    pub title: Rect,
    /// The first line of the notes.
    pub notes: Rect,
    pub user: Rect,
    pub password: Rect,
    pub ok: Rect,
    pub cancel: Rect,
}

/// `whole`: the page area belongs to the page of another address, which is
/// not on show while its server asks.
fn layout(area: Rect, s: f32, touch: bool, notes: usize, whole: bool) -> Layout {
    let (pad, gap, h) = (12.0 * s, 8.0 * s, if touch { 44.0 } else { 34.0 } * s);
    let (title_h, note_h) = (24.0 * s, 20.0 * s);
    let w = (area.w - 2.0 * pad).clamp(1.0, 440.0 * s);
    let x = area.x + (area.w - w) / 2.0;
    let title = Rect::new(x, area.y + pad, w, title_h);
    let first = Rect::new(x, title.bottom(), w, note_h);
    let y = first.y + note_h * notes as f32 + gap;
    let tall = y + 3.0 * h + 2.0 * gap + pad <= area.bottom();
    // With the keyboard of a phone on its side there is room for two rows.
    let (user, password) = if tall {
        (Rect::new(x, y, w, h), Rect::new(x, y + h + gap, w, h))
    } else {
        let half = (w - gap) / 2.0;
        (Rect::new(x, y, half, h), Rect::new(x + half + gap, y, half, h))
    };
    let button = Rect::new(x + w - 100.0 * s, password.bottom() + gap, 100.0 * s, h);
    let ok = Rect::new(button.x - gap - button.w, button.y, button.w, h);
    let panel = Rect::new(area.x, area.y, area.w, button.bottom() + pad - area.y);
    Layout { cover: if whole { Rect::new(area.x, area.y, area.w, area.h.max(panel.h)) } else { panel }, panel, title, notes: first, user, password, ok, cancel: button }
}

impl App {
    pub(super) fn sign_in(&self) -> Option<&Dialog> {
        self.tab()?.sign_ins.current()
    }

    pub(super) fn sign_in_layout(&self) -> Option<Layout> {
        let dialog = self.sign_in()?;
        let chrome = self.chrome();
        Some(layout(chrome.page_area(), chrome.s, chrome.mobile, dialog.notes().len(), dialog.question.navigation))
    }

    /// Is this point of the window the browser's while it asks?
    pub(super) fn sign_in_covers(&self, x: f32, y: f32) -> bool {
        self.sign_in_layout().is_some_and(|l| l.cover.contains(x, y))
    }

    pub(super) fn on_sign_in(&mut self, tab_id: u64, epoch: u64, message: SignIn) {
        let Some(idx) = self.tab_index(tab_id) else { return };
        match message {
            SignIn::Ask { token, question, reply } => {
                // (Dropped, the reply is a no: a replaced renderer's request.)
                if self.tabs[idx].content.as_ref().map(|c| c.epoch) != Some(epoch) { return; }
                if !self.tabs[idx].sign_ins.take(token, question, reply) { return; }
                if idx == self.active { self.dismiss_network_prompt(); }
                // It does not catch what is being written in the page.
                let typing = self.page_key.is_some_and(|at| at.elapsed() < TYPING);
                if idx == self.active && self.ui_focus == UiFocus::Page && typing { return self.hold_keys(); }
            }
            SignIn::Gone(token) => {
                let here = idx == self.active && self.on_login();
                if self.tabs[idx].sign_ins.withdraw(token) && here { return self.hold_keys(); }
            }
        }
        if idx == self.active {
            self.focus_sign_in();
        }
    }

    /// Has a dialog the keyboard (or had one, when it was taken away)? What
    /// comes next is a name or password, even if no letter of it is there yet.
    pub(super) fn on_login(&self) -> bool {
        self.ui_focus == UiFocus::SignIn && (self.keys_held || self.sign_in().is_some())
    }

    /// Is there something in the dialog the user writes in?
    pub(super) fn login_begun(&self) -> bool {
        self.ui_focus == UiFocus::SignIn && !self.keys_held && self.sign_in().is_some_and(Dialog::written)
    }

    /// Change the questions of a tab. Unless the user did it, the password
    /// they are writing, or about to, goes nowhere.
    pub(super) fn end_sign_ins(&mut self, idx: usize, end: impl FnOnce(&mut SignIns)) {
        let here = idx == self.active && self.on_login() && !self.by_hand;
        if let Some(tab) = self.tabs.get_mut(idx) { end(&mut tab.sign_ins); }
        if idx != self.active { return; }
        if here { self.hold_keys(); } else { self.focus_sign_in(); }
    }

    /// The dialog went away under the user's hands, or came up under them:
    /// what they type goes nowhere (neither to the page nor to a dialog) until
    /// they press something in the window.
    pub(super) fn hold_keys(&mut self) {
        self.close_popups();
        self.keys_held = true;
        self.ui_focus = UiFocus::SignIn;
        self.focus_sign_in();
    }

    /// The user pressed: they see what is there now.
    pub(super) fn free_keys(&mut self) {
        if std::mem::take(&mut self.keys_held) { self.focus_sign_in(); }
    }

    /// The dialog of the tab on show takes the keyboard from the page (not
    /// from a field of the browser), or gives it back.
    pub(super) fn focus_sign_in(&mut self) {
        let asks = self.sign_in().is_some();
        if asks && self.page_fullscreen {
            self.leave_page_fullscreen();
        }
        self.keys_held &= self.ui_focus == UiFocus::SignIn;
        if self.keys_held {
            // (Until the user presses.)
        } else if asks {
            if self.ui_focus == UiFocus::Page {
                self.close_popups();
                self.ui_focus = UiFocus::SignIn;
            }
        } else if self.ui_focus == UiFocus::SignIn {
            self.ui_focus = if self.save_prompt.is_some() { UiFocus::Prompt } else { UiFocus::Page };
        }
        self.sign_in_keyboard();
        self.request_redraw();
    }

    /// Who gets the keyboard when the page would: nothing but the user's
    /// press takes it from a dialog.
    pub(super) fn page_focus(&self) -> UiFocus {
        if self.sign_in().is_some() || self.ui_focus == UiFocus::SignIn { UiFocus::SignIn } else { UiFocus::Page }
    }

    /// Tell the system's keyboard when it writes a password.
    fn sign_in_keyboard(&self) {
        use winit::window::ImePurpose;
        let secret = self.ui_focus == UiFocus::SignIn && self.sign_in().is_some_and(|d| d.on_password);
        if let Some(window) = &self.window {
            window.set_ime_purpose(if secret { ImePurpose::Password } else { ImePurpose::Normal });
        }
    }

    pub(super) fn sign_in_dialog(&mut self) -> Option<&mut Dialog> {
        let active = self.active;
        self.tabs.get_mut(active)?.sign_ins.open.front_mut()
    }

    /// The other field.
    pub(super) fn sign_in_switch(&mut self, to_password: Option<bool>) {
        if let Some(dialog) = self.sign_in_dialog() {
            dialog.on_password = to_password.unwrap_or(!dialog.on_password);
            self.ui_focus = UiFocus::SignIn;
        }
        self.sign_in_keyboard();
        self.request_redraw();
    }

    /// Enter: on to the password, then send.
    pub(super) fn sign_in_enter(&mut self) {
        match self.sign_in() {
            Some(d) if !d.settled() => {}
            Some(d) if !d.on_password && d.password.text.is_empty() => self.sign_in_switch(Some(true)),
            Some(_) => self.answer_sign_in(true),
            None => {}
        }
    }

    pub(super) fn answer_sign_in(&mut self, accept: bool) {
        let active = self.active;
        if let Some(tab) = self.tabs.get_mut(active) {
            tab.sign_ins.finish(accept);
        }
        self.focus_sign_in();
    }

    /// A press in the window: true when it is the dialog's.
    pub(super) fn press_sign_in(&mut self, x: f32, y: f32, left: bool) -> bool {
        let Some(l) = self.sign_in_layout().filter(|l| l.cover.contains(x, y)) else { return false };
        if !left { return true; }
        self.blur_url_field();
        if l.user.contains(x, y) {
            self.sign_in_switch(Some(false));
        } else if l.password.contains(x, y) {
            self.sign_in_switch(Some(true));
        } else if l.cancel.contains(x, y) {
            self.answer_sign_in(false);
        } else if l.ok.contains(x, y) && self.sign_in().is_some_and(Dialog::settled) {
            self.answer_sign_in(true);
        }
        true
    }

    pub(super) fn draw_sign_in(&mut self) {
        let Some(l) = self.sign_in_layout() else { return };
        let (s, p) = (self.chrome().s, *pal());
        let fonts = self.engine.fonts.clone();
        let focused = self.ui_focus == UiFocus::SignIn && !self.keys_held;
        let composed = self.composed_in(UiFocus::SignIn);
        let Some(d) = self.tabs.get(self.active).and_then(|t| t.sign_ins.current()) else { return };
        let canvas = &mut self.canvas;
        canvas.push_clip(l.cover);
        canvas.fill_rect(l.cover, p.chrome_bg);
        canvas.fill_rect(l.panel, p.notice_bg);
        canvas.fill_rect(Rect::new(l.panel.x, l.panel.bottom() - 1.0, l.panel.w, 1.0), p.separator);
        // The end of a host name is what tells whose it is: a long one loses
        // its start.
        let size = 15.0 * s;
        let lead = fonts.measure(self.ui_font, size, d.title());
        let host = keep_end(&d.question.host, |text| fonts.measure(self.ui_font_bold, size, text) <= l.title.w - lead);
        let baseline = baseline_in(&fonts, self.ui_font, size, l.title);
        canvas.draw_text(&fonts, self.ui_font, size, d.title(), l.title.x, baseline, p.text);
        canvas.draw_text(&fonts, self.ui_font_bold, size, &host, l.title.x + lead, baseline, p.text);
        for (i, note) in d.notes().into_iter().enumerate() {
            let row = Rect::new(l.notes.x, l.notes.y + i as f32 * l.notes.h, l.notes.w, l.notes.h);
            canvas.draw_text(&fonts, self.ui_font_bold, UI_FONT * s, note, row.x, baseline_in(&fonts, self.ui_font_bold, UI_FONT * s, row), p.text);
        }
        for (rect, field, label, secret) in [(l.user, &d.user, "User name", false), (l.password, &d.password, "Password", true)] {
            let shown = if secret { masked(field) } else { field.clone() };
            let here = focused && d.on_password == secret;
            let view = FieldView { composed: composed.filter(|_| here && !secret), ..FieldView::new(rect, &shown.text, shown.caret, if here { shown.selection() } else { None }, here, label) };
            draw_field(canvas, &fonts, self.ui_font, s, &view);
        }
        for (r, label, primary) in [(l.ok, "Sign in", true), (l.cancel, "Cancel", false)] {
            canvas.fill_rounded_rect(r, 4.0 * s, if primary { p.accent } else { p.field_bg });
            canvas.stroke_rect(r, [1.0; 4], [p.separator; 4], [0; 4], 4.0 * s);
            draw_centered(canvas, &fonts, self.ui_font, chrome::UI_FONT * s, label, r, if primary { p.on_accent } else { p.text });
        }
        canvas.pop_clip();
    }
}

/// The longest end of `text` that `fits`, after an ellipsis when it is cut.
pub(super) fn keep_end(text: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(text) {
        return text.to_string();
    }
    text.char_indices().skip(1).map(|(i, _)| format!("…{}", &text[i..])).find(|cut| fits(cut)).unwrap_or_else(|| "…".into())
}

/// A field with a dot for each character.
fn masked(field: &TextBuffer) -> TextBuffer {
    let dots = |bytes: usize| field.text[..bytes].chars().count() * '•'.len_utf8();
    TextBuffer { text: "•".repeat(field.text.chars().count()), caret: dots(field.caret), anchor: field.anchor.map(dots) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::snapshots::{headless_app, lock, save_png, tab};
    use std::sync::mpsc::Receiver;

    fn question(host: &str) -> AuthQuestion {
        AuthQuestion { host: host.into(), proxy: false, encrypted: true, again: false, navigation: true, by_user: false }
    }

    fn ask(app: &mut App, idx: usize, q: AuthQuestion) -> Receiver<Option<Credentials>> {
        let (reply, answer) = channel();
        static TOKEN: AtomicU64 = AtomicU64::new(1000);
        app.tabs[idx].sign_ins.take(TOKEN.fetch_add(1, Ordering::Relaxed), q, reply);
        if idx == app.active { app.focus_sign_in(); }
        answer
    }

    fn settle(app: &mut App) {
        app.sign_in_dialog().unwrap().since = Instant::now().checked_sub(GUARD).unwrap();
    }

    fn centre(r: Rect) -> (f32, f32) {
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    #[test]
    fn typed_text_goes_to_the_dialog_and_enter_sends_it_when_it_has_settled() {
        let _guard = lock();
        let mut app = headless_app("auth-keys");
        let idx = tab(&mut app, "A", "https://a.test/");
        app.active = idx;
        let answer = ask(&mut app, idx, question("https://a.test"));
        assert_eq!(app.ui_focus, UiFocus::SignIn);
        app.handle_text_input("ann");
        app.sign_in_enter();
        assert!(!app.sign_in().unwrap().on_password, "a key meant for the page does nothing yet");
        settle(&mut app);
        app.sign_in_enter();
        assert!(app.sign_in().unwrap().on_password);
        app.handle_text_input("p@ss\n");
        app.sign_in_enter();
        assert_eq!(answer.try_recv().unwrap(), Credentials::new("ann", "p@ss"));
        assert!(app.sign_in().is_none() && app.ui_focus == UiFocus::Page);
    }

    #[test]
    fn a_press_never_reaches_the_page_under_the_dialog() {
        let _guard = lock();
        for (mobile, height) in [(false, 800), (true, 800), (true, 300)] {
            let mut app = headless_app("auth-press");
            app.force_mobile = mobile;
            let idx = tab(&mut app, "A", "http://a.test/");
            app.active = idx;
            app.paint(720, height);
            let answer = ask(&mut app, idx, AuthQuestion { again: true, encrypted: false, ..question("http://a.test") });
            let l = app.sign_in_layout().unwrap();
            for r in [l.title, l.user, l.password, l.ok, l.cancel] {
                assert!(r.x >= l.panel.x && r.right() <= l.panel.right() && r.bottom() <= l.panel.bottom(), "{l:?}");
            }
            assert!(l.user.intersect(&l.password).is_empty() && l.ok.right() < l.cancel.x);
            if mobile { assert!(l.ok.h >= 44.0 && l.user.h >= 44.0); }
            let (x, y) = centre(l.ok);
            assert!(app.press_sign_in(x, y, true));
            assert!(answer.try_recv().is_err(), "too soon to be meant");
            let (x, y) = centre(l.password);
            assert!(app.press_sign_in(x, y, true) && app.sign_in().unwrap().on_password);
            assert!(app.sign_in_covers(l.cover.x + 1.0, l.cover.bottom() - 1.0) && !app.sign_in_covers(l.cover.x, l.cover.y - 1.0));
            let (x, y) = centre(l.cancel);
            assert!(app.press_sign_in(x, y, true));
            assert_eq!(answer.try_recv().unwrap(), None);
        }
    }

    #[test]
    fn the_dialog_is_dark_in_the_dark_theme() {
        let _guard = lock();
        let mut app = headless_app("auth-dark");
        app.settings.theme = crate::settings::ThemeChoice::Dark;
        app.apply_theme();
        let mut light = Vec::new();
        for mobile in [true, false] {
            app.force_mobile = mobile;
            let idx = tab(&mut app, "A", "http://a.test/");
            app.active = idx;
            let _answer = ask(&mut app, idx, AuthQuestion { again: true, encrypted: false, ..question("http://a.test") });
            app.handle_text_input("ann");
            app.paint(720, 800);
            save_png(&app.canvas, if mobile { "dark-phone-sign-in.png" } else { "dark-desktop-sign-in.png" });
            let n = app.canvas.data.iter().filter(|&&p| { let c = rabbithole_engine::gfx::Color::from_u32(p); c.r.min(c.g).min(c.b) > 0xa0 }).count();
            light.push(n * 100 / app.canvas.data.len());
        }
        app.settings.theme = crate::settings::ThemeChoice::Light;
        app.apply_theme();
        assert!(light.iter().all(|&l| l < 6), "{light:?} % of the window is light");
    }

    #[test]
    fn a_page_that_was_told_no_twice_stops_asking_until_the_user_goes_somewhere() {
        let _guard = lock();
        let mut app = headless_app("auth-limit");
        let idx = tab(&mut app, "A", "https://a.test/");
        app.active = idx;
        for _ in 0..REFUSALS {
            let answer = ask(&mut app, idx, question("https://a.test"));
            app.answer_sign_in(false);
            assert_eq!(answer.try_recv().unwrap(), None);
        }
        let answer = ask(&mut app, idx, question("https://a.test"));
        assert!(app.sign_in().is_none());
        assert_eq!(answer.try_recv().unwrap(), None);
        let _answer = ask(&mut app, idx, AuthQuestion { by_user: true, ..question("https://a.test") });
        assert!(app.sign_in().is_some());
        app.tabs[idx].sign_ins.reset();
        let waiting: Vec<_> = (0..MAX_OPEN + 1).map(|_| ask(&mut app, idx, question("https://a.test"))).collect();
        assert_eq!(waiting.iter().filter(|a| a.try_recv().is_ok()).count(), 1, "the one too many");
    }

    #[test]
    fn a_page_that_loads_itself_again_is_no_user() {
        let _guard = lock();
        let mut app = headless_app("auth-script");
        let idx = tab(&mut app, "A", "https://a.test/");
        app.active = idx;
        let typed = || AuthQuestion { by_user: true, ..question("https://a.test") };
        for _ in 0..REFUSALS {
            let _answer = ask(&mut app, idx, question("https://a.test"));
            app.answer_sign_in(false);
        }
        let unanswered = app.tabs[idx].sign_ins.unanswered();
        app.tabs[idx].sign_ins.reset();
        app.tabs[idx].sign_ins.script_went(unanswered);
        let _answer = ask(&mut app, idx, typed());
        assert!(app.sign_in().is_none());
        app.tabs[idx].sign_ins.forgive();
        let _answer = ask(&mut app, idx, typed());
        assert!(app.sign_in().is_some());
    }

    /// What a renderer may say while the browser asks takes neither the
    /// keyboard nor the screen from the dialog.
    #[test]
    fn a_page_gets_no_key_and_draws_no_menu_while_the_browser_asks() {
        let _guard = lock();
        let mut app = headless_app("auth-steal");
        let idx = tab(&mut app, "A", "https://a.test/");
        app.active = idx;
        let id = app.tabs[idx].id;
        let (handle, sent) = crate::gui::content::ContentHandle::detached(id, 1, None);
        app.tabs[idx].content = Some(handle);
        let _answer = ask(&mut app, idx, question("https://b.test"));
        app.tabs[idx].state.editing = true;
        let request = rabbithole_engine::net::Request::get(rabbithole_engine::net::Url::parse("mailto:a@a.test").unwrap());
        app.on_content(None, id, 1, FromContent::Navigate { request, push_history: true });
        app.on_content(None, id, 1, FromContent::SelectDropdown { node: 1, options: vec![("x".into(), true, false)], rect: Rect::new(0.0, 0.0, 9.0, 9.0) });
        assert!(app.dropdown.is_none() && app.ui_focus == UiFocus::SignIn);
        app.handle_text_input("ann");
        assert_eq!(app.sign_in().unwrap().user.text, "ann");
        assert!(!sent().iter().any(|m| matches!(m, crate::gui::content::ToContent::Text(_))));
    }

    #[test]
    fn the_rest_of_a_password_goes_nowhere_when_its_dialog_is_taken_away() {
        let _guard = lock();
        let mut app = headless_app("auth-gone");
        let idx = tab(&mut app, "A", "https://a.test/");
        app.active = idx;
        let (id, gone) = (app.tabs[idx].id, |app: &App| SignIn::Gone(app.sign_in().unwrap().token));
        let (handle, sent) = crate::gui::content::ContentHandle::detached(id, 1, None);
        app.tabs[idx].content = Some(handle);
        let _first = ask(&mut app, idx, question("https://a.test"));
        let _second = ask(&mut app, idx, question("https://x.a.test"));
        settle(&mut app);
        app.sign_in_switch(Some(true));
        app.handle_text_input("hus");
        app.tabs[idx].sign_ins.open[1].since = Instant::now().checked_sub(GUARD).unwrap();
        let message = gone(&app);
        app.on_sign_in(id, 1, message);
        assert!(!app.sign_in().unwrap().settled(), "it has only now come up");
        app.handle_text_input("h");
        assert!(!app.sign_in().unwrap().written(), "nor does the next dialog get it");
        let message = gone(&app);
        app.on_sign_in(id, 1, message);
        app.handle_text_input("hush");
        assert!(app.sign_in().is_none() && app.ui_focus == UiFocus::SignIn && app.page_focus() == UiFocus::SignIn);
        app.free_keys();
        assert_eq!(app.ui_focus, UiFocus::Page, "a press gives the keyboard back");
        assert!(!sent().iter().any(|m| matches!(m, crate::gui::content::ToContent::Text(_))));
        // Nor the first letter, which comes just too late.
        let _third = ask(&mut app, idx, question("https://a.test"));
        let message = gone(&app);
        app.on_sign_in(id, 1, message);
        app.handle_text_input("a");
        assert!(!sent().iter().any(|m| matches!(m, crate::gui::content::ToContent::Text(_))));
        // It leaves the keyboard where it was if that is not the dialog.
        app.free_keys();
        let _fourth = ask(&mut app, idx, question("https://a.test"));
        app.ui_focus = UiFocus::Url;
        let message = gone(&app);
        app.on_sign_in(id, 1, message);
        assert!(app.ui_focus == UiFocus::Url && !app.keys_held);
    }

    /// A tab whose page can be written to, and what was sent to it.
    fn heard(app: &mut App, name: &str) -> (usize, u64, impl Fn() -> bool) {
        let idx = tab(app, name, &format!("https://{name}.test/"));
        let id = app.tabs[idx].id;
        let (handle, sent) = crate::gui::content::ContentHandle::detached(id, 1, None);
        app.tabs[idx].content = Some(handle);
        (idx, id, move || sent().iter().any(|m| matches!(m, crate::gui::content::ToContent::Text(_) | crate::gui::content::ToContent::Key(_))))
    }

    /// However a page makes the dialog go: the tab closed by the page that
    /// opened it, another tab brought to the front, a load or the history.
    #[test]
    fn no_way_to_take_a_dialog_away_gives_the_page_what_is_being_typed() {
        let _guard = lock();
        for (way, begun) in ["closed", "covered", "moved", "history"].into_iter().flat_map(|way| [(way, true), (way, false)]) {
            let mut app = headless_app("auth-ways");
            let (evil, _, evil_heard) = heard(&mut app, "evil");
            let (bank, _, bank_heard) = heard(&mut app, "bank");
            app.active = bank;
            app.tabs[bank].return_to = Some(app.tabs[evil].id);
            let _answer = ask(&mut app, bank, question("https://bank.test"));
            if begun {
                app.sign_in_switch(Some(true));
                app.handle_text_input("hus");
            }
            match way {
                "closed" => { app.close_tab_keep_app(bank); }
                "covered" => app.activate_tab(evil),
                "moved" => app.end_sign_ins(bank, SignIns::close),
                _ => app.end_sign_ins(bank, SignIns::reset),
            }
            app.handle_text_input("h1");
            assert!(!evil_heard() && !bank_heard(), "{way} {begun}");
            // The page asks at once for a login of its own: not that either.
            let active = app.active;
            let _mine = ask(&mut app, active, question("https://evil.test"));
            app.handle_text_input("h2");
            assert!(!app.sign_in().unwrap().written(), "{way} {begun}");
            app.free_keys();
            app.handle_text_input("x");
            assert!(app.sign_in().unwrap().written(), "{way}");
        }
        // The user's own change of tab holds nothing.
        let mut app = headless_app("auth-own-way");
        let (other, _, other_heard) = heard(&mut app, "other");
        let (bank, _, _) = heard(&mut app, "bank");
        app.active = bank;
        let _answer = ask(&mut app, bank, question("https://bank.test"));
        app.handle_text_input("ann");
        app.by_hand = true;
        app.activate_tab(other);
        app.by_hand = false;
        app.handle_text_input("hello");
        assert!(other_heard());
    }

    #[test]
    fn a_dialog_does_not_catch_what_is_being_written_in_the_page() {
        let _guard = lock();
        let mut app = headless_app("auth-typing");
        let (idx, id, _) = heard(&mut app, "a");
        app.active = idx;
        app.handle_text_input("dear ");
        let (reply, _answer) = channel();
        app.on_sign_in(id, 1, SignIn::Ask { token: 1, question: question("https://a.test"), reply });
        app.handle_text_input("sir");
        assert!(app.sign_in().is_some_and(|d| !d.written()));
        app.free_keys();
        app.handle_text_input("ann");
        assert_eq!(app.sign_in().unwrap().user.text, "ann");
    }

    #[test]
    fn a_download_that_asks_for_a_name_waits_for_the_password() {
        let _guard = lock();
        let mut app = headless_app("auth-download");
        let (idx, _, _) = heard(&mut app, "a");
        app.active = idx;
        let _answer = ask(&mut app, idx, question("https://a.test"));
        app.handle_text_input("an");
        let (reply, _path) = channel();
        app.on_download(crate::gui::loader::DownloadEvent::Ask { url: "https://a.test/f".into(), suggested: "/tmp/file.bin".into(), reply });
        app.handle_text_input("n");
        assert_eq!(app.sign_in().unwrap().user.text, "ann");
        assert!(app.save_prompt.as_ref().unwrap().field.text.ends_with("file.bin"));
        app.answer_sign_in(false);
        assert_eq!(app.ui_focus, UiFocus::Prompt, "its turn");
    }

    #[test]
    fn a_page_that_takes_its_questions_back_soon_asks_no_more() {
        let _guard = lock();
        let mut app = headless_app("auth-withdrawn");
        let (idx, id, _) = heard(&mut app, "a");
        app.active = idx;
        let mut shown = 0;
        for token in 0..20 {
            let (reply, _answer) = channel();
            app.on_sign_in(id, 1, SignIn::Ask { token, question: question("https://a.test"), reply });
            shown += usize::from(app.sign_in().is_some());
            app.on_sign_in(id, 1, SignIn::Gone(token));
        }
        assert_eq!(shown, usize::from(WITHDRAWN));
        app.tabs[idx].sign_ins.forgive();
        let _answer = ask(&mut app, idx, question("https://a.test"));
        assert!(app.sign_in().is_some());
    }

    #[test]
    fn a_question_belongs_to_its_tab_and_ends_with_it() {
        let _guard = lock();
        let mut app = headless_app("auth-tabs");
        let front = tab(&mut app, "A", "https://a.test/");
        let back = tab(&mut app, "B", "https://b.test/");
        app.active = front;
        let answer = ask(&mut app, back, question("https://b.test"));
        assert!(app.sign_in().is_none() && app.ui_focus == UiFocus::Page);
        app.active = back;
        assert!(app.sign_in().is_some());
        app.tabs.pop();
        app.active = front;
        assert_eq!(answer.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn a_request_given_up_takes_its_question_back() {
        let (sink_tx, sink_rx) = channel();
        let sink_tx = std::sync::Mutex::new(sink_tx);
        let asker = Asker { tab: 1, epoch: 1, sink: std::sync::Arc::new(move |_, _, msg| { let _ = sink_tx.lock().unwrap().send(msg); }), gone: Box::new(|| true) };
        assert_eq!(asker.ask(&question("https://a.test")), None);
        let FromContent::SignIn(SignIn::Ask { token, .. }) = sink_rx.try_recv().unwrap() else { panic!() };
        assert!(matches!(sink_rx.try_recv().unwrap(), FromContent::SignIn(SignIn::Gone(t)) if t == token));
    }

    #[test]
    fn a_long_name_keeps_the_end_and_a_password_is_never_drawn() {
        assert_eq!(keep_end("https://bank.test.evil.example", |t| t.chars().count() <= 13), "…evil.example");
        assert_eq!(keep_end("https://a.test", |_| true), "https://a.test");
        let mut field = TextBuffer::new("aé🔑z");
        field.caret = "aé".len();
        field.anchor = Some(0);
        let shown = masked(&field);
        assert_eq!((shown.text.as_str(), shown.caret, shown.anchor), ("••••", 6, Some(0)));
        let _guard = lock();
        let mut app = headless_app("auth-draw");
        let idx = tab(&mut app, "A", "http://a.test/");
        app.active = idx;
        for mobile in [false, true] {
            app.force_mobile = mobile;
            app.tabs[idx].sign_ins.reset();
            let _answer = ask(&mut app, idx, AuthQuestion { again: true, encrypted: false, ..question("http://printer.a-very-long-name-that-goes-on-and-on.example.test:8080") });
            app.handle_text_input("ann");
            app.sign_in_switch(Some(true));
            app.handle_text_input("secret");
            app.paint(720, 600);
            save_png(&app.canvas, if mobile { "sign-in-mobile.png" } else { "sign-in.png" });
            let secret: Vec<_> = app.canvas.data.clone();
            app.sign_in_dialog().unwrap().password.set_text("tercas");
            app.paint(720, 600);
            assert_eq!(secret, app.canvas.data, "the picture says only how long it is");
        }
    }
}
