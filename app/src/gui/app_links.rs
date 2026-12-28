//! Links to other programs: `mailto:`, `tel:`, the scheme of an app, and
//! Android's `intent:`, which names an app and says what to do without it.
//! However a page goes to one (a link, a script, a form, a redirect), the
//! request comes here. The page stays, nothing enters the history, and the
//! program is started only for a press of the user the browser has seen and
//! after they said yes to a question that names who asks.
//!
//! The system's part is small and behind [`Programs`]: it reads the address,
//! cleans it and starts it (`MainActivity`). What is decided is decided here.

use std::rc::Rc;
use std::time::{Duration, Instant};

use rabbithole_engine::gfx::Rect;
use rabbithole_engine::net::{Initiator, RedirectMode, Request, Url};

use super::chrome::{baseline_in, draw_centered, ellipsize, pal, UI_FONT};
use super::ipc::sites;
use super::popup::{Blocked, LINK_ACTIVATION};
use super::tab::{Tab, ACTIVATION};
use super::{client_may_open, App};

/// Elsewhere these addresses are treated as they always were.
pub(crate) const ON: bool = cfg!(any(test, target_os = "android"));
/// Longest address given to the system.
const MAX_ADDRESS: usize = 32 << 10;
/// Longest name of a program shown.
#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
const MAX_NAME: usize = 40;
/// A press meant for the page must not answer a question that has just come up.
const GUARD: Duration = Duration::from_millis(500);

const REFUSED: &str = "This link cannot be opened";
const NOBODY: &str = "No app opens this link";

/// Is `url` for another program, and does this browser take care of it?
pub(crate) fn taken(url: &Url) -> bool {
    ON && url.leaves_browser()
}

/// Schemes no page may give to another program: they reach files, the data
/// of apps or a browser's own pages, or hide another address.
fn refused_scheme(scheme: &str) -> bool {
    let refused = ["file", "content", "javascript", "data", "about", "blob", "rabbithole", "jar", "filesystem", "view-source", "chrome", "resource", "android-app", "intent"];
    refused.iter().any(|s| scheme.eq_ignore_ascii_case(s))
}

/// What the system is given for `url`: none when it may not have it.
fn address(url: &Url) -> Option<String> {
    if !url.leaves_browser() || url.scheme != "intent" && refused_scheme(&url.scheme) { return None; }
    let text = url.to_string();
    (text.len() <= MAX_ADDRESS && !text.chars().any(|c| c.is_control() || c == ' ')).then_some(text)
}

/// The name of an Android package, and nothing else.
fn is_package(name: &str) -> bool {
    name.len() <= 255 && name.contains('.')
        && name.split('.').all(|part| part.starts_with(|c: char| c.is_ascii_alphabetic()) && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// A program's name, which its author chose, as it can be shown.
#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
fn shown_name(name: &str) -> Option<String> {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let name: String = name.chars().filter(|&c| !hidden(c)).take(MAX_NAME).collect();
    Some(name.trim().to_string()).filter(|name| !name.is_empty())
}

/// Who takes an address, as far as the system tells.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
pub(crate) enum Handler {
    Nobody,
    /// It does not say (Android 11 hides most apps), or there are several.
    Unknown,
    Named(String),
}

/// What the system reads in an address.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Found {
    /// Of the address the program gets, empty without one.
    pub scheme: String,
    /// That address, when it is one of the web.
    pub web: Option<String>,
    pub package: Option<String>,
    /// The package is this browser.
    pub ours: bool,
    /// Where the page would go without the program.
    pub fallback: Option<String>,
    pub handler: Handler,
}

impl Found {
    /// The lines `MainActivity.describeLink` answers with.
    #[cfg(any(test, target_os = "android"))]
    pub(super) fn read(text: &str) -> Option<Found> {
        let lines: Vec<&str> = text.split('\n').collect();
        let &[scheme, web, package, ours, fallback, handler, name] = lines.as_slice() else { return None };
        let some = |text: &str| (!text.is_empty()).then(|| text.to_string());
        let handler = match handler {
            "nobody" => Handler::Nobody,
            "one" => shown_name(name).map_or(Handler::Unknown, Handler::Named),
            _ => Handler::Unknown,
        };
        Some(Found { scheme: scheme.to_string(), web: some(web), package: some(package), ours: ours == "ours", fallback: some(fallback), handler })
    }
}

/// How the start of a program went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
pub(crate) enum Started {
    Yes,
    Nobody,
    Refused,
}

/// The programs of the system.
pub(crate) trait Programs {
    /// Read `address` without starting anything. None: it makes no sense.
    fn look(&self, address: &str) -> Option<Found>;
    fn start(&self, address: &str) -> Started;
}

/// A system that is not asked.
#[cfg(not(target_os = "android"))]
struct NoPrograms;
#[cfg(not(target_os = "android"))]
impl Programs for NoPrograms {
    fn look(&self, _: &str) -> Option<Found> { None }
    fn start(&self, _: &str) -> Started { Started::Refused }
}

pub(crate) fn system() -> Rc<dyn Programs> {
    #[cfg(target_os = "android")]
    return Rc::new(super::android::System);
    #[cfg(not(target_os = "android"))]
    Rc::new(NoPrograms)
}

/// What to do with a link.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// Ask the user for this program.
    Ask(Option<String>),
    /// Load this in the browser instead.
    Load(Url),
    /// Ask the user whether to look for this package in the store.
    Store(String),
    Nobody,
    Refuse,
}

/// `may_load`: the asker may load something else instead.
fn first_step(found: &Found, may_load: bool) -> Step {
    if refused_scheme(&found.scheme) || found.package.as_deref().is_some_and(|name| !is_package(name)) {
        return Step::Refuse;
    }
    match &found.handler {
        _ if found.ours => without(found, may_load),
        Handler::Nobody => without(found, may_load),
        Handler::Unknown => Step::Ask(None),
        Handler::Named(name) => Step::Ask(Some(name.clone())),
    }
}

/// The program is not there.
fn without(found: &Found, may_load: bool) -> Step {
    let web = |text: &Option<String>| {
        let mut url = Url::parse_absolute(text.as_deref()?.trim()).filter(|url| url.is_http() && url.has_host && !url.host.is_empty())?;
        // (No page signs the user in on the way.)
        (url.username, url.password) = Default::default();
        Some(url)
    };
    if let Some(url) = web(&found.fallback).or_else(|| web(&found.web)).filter(|_| may_load) { return Step::Load(url); }
    match &found.package {
        Some(package) if !found.ours && is_package(package) => Step::Store(package.clone()),
        _ => Step::Nobody,
    }
}

/// Who goes to a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// The user, in the browser's own menus, notices or address field.
    User,
    /// The page, instead of itself.
    Page,
    /// The page or a frame in its process, in a new tab.
    Tab,
    /// A frame in another process, just after a press the browser sent it.
    Frame,
    /// The server that answered a navigation of the tab.
    Redirect,
}

/// Is `client` of the site of the page on show? (A frame of another site has
/// a process of its own and comes as [`By::Frame`]; without processes
/// nobody knows whose the press was.)
fn of_page(shown: Option<&Url>, client: &Initiator) -> bool {
    let Some(shown) = shown.filter(|url| url.is_http()) else { return true };
    client.creator().is_some_and(|from| sites::key_for_url(from) == sites::key_for_url(shown))
}

/// Spend the user's press for a program: one opens one. A redirect has the
/// press of the navigation it belongs to, and the page such a navigation led
/// to has it too, once.
fn spend_press(tab: &mut Tab, by: By, request: &Request) -> bool {
    let led = tab.led.is_some_and(|at| at.elapsed() < LINK_ACTIVATION);
    let within = if request.user_activation || by == By::Frame { LINK_ACTIVATION } else { ACTIVATION };
    let pressed = match by {
        By::User => true,
        By::Redirect => led,
        By::Frame => tab.presses.last(within).is_some(),
        By::Page | By::Tab => of_page(tab.current_url.as_ref(), request.client()) && (led || tab.presses.last(within).is_some()),
    };
    if pressed {
        tab.led = None;
        tab.presses.forget();
    }
    pressed
}

/// A link on its way to a program.
#[derive(Clone)]
struct Link {
    address: String,
    found: Found,
    request: Request,
    by: By,
    /// The document the tab showed.
    document: u64,
}

impl Link {
    fn may_load(&self) -> bool {
        self.request.redirect != RedirectMode::Error
    }
}

#[derive(Debug, Clone, PartialEq)]
enum What {
    Program(Option<String>),
    Store(String),
}

/// The question on show.
pub(crate) struct Ask {
    what: What,
    link: Link,
    since: Instant,
}

impl Ask {
    fn title(&self) -> String {
        match &self.what {
            What::Program(Some(name)) => format!("Open in {name}?"),
            What::Program(None) => "Open in another app?".into(),
            What::Store(_) => "Look for the app in the store?".into(),
        }
    }

    fn notes(&self, private: bool) -> Vec<String> {
        let mut notes = Vec::new();
        if matches!(self.what, What::Store(_)) { notes.push("This link needs an app that is not installed.".to_string()); }
        notes.push(match self.link.request.client() {
            Initiator::Browser => "The browser stays open.".into(),
            client => match client.creator().map(Url::origin).filter(|origin| origin != "null") {
                Some(origin) => format!("Asked by {origin}"),
                None => "Asked by a page without an address".into(),
            },
        });
        if private { notes.push("The app is not part of this private window.".into()); }
        notes
    }
}

#[derive(Debug, Clone, Copy)]
struct Layout {
    /// What the browser takes the presses of.
    cover: Rect,
    panel: Rect,
    title: Rect,
    /// The first note.
    note: Rect,
    open: Rect,
    cancel: Rect,
}

fn layout(area: Rect, s: f32, touch: bool, notes: usize) -> Layout {
    let (pad, gap, h, line) = (12.0 * s, 8.0 * s, if touch { 44.0 } else { 34.0 } * s, 20.0 * s);
    let w = (area.w - 2.0 * pad).clamp(1.0, 440.0 * s);
    let x = area.x + (area.w - w) / 2.0;
    let title = Rect::new(x, area.y + pad, w, 24.0 * s);
    let note = Rect::new(x, title.bottom(), w, line);
    let y = note.y + line * notes as f32 + gap;
    let cancel = Rect::new(x + w - 100.0 * s, y, 100.0 * s, h);
    let open = Rect::new(cancel.x - gap - cancel.w, y, cancel.w, h);
    let panel = Rect::new(area.x, area.y, area.w, cancel.bottom() + pad - area.y);
    Layout { cover: Rect::new(area.x, area.y, area.w, area.h.max(panel.h)), panel, title, note, open, cancel }
}

impl App {
    /// Tab `idx` was asked to go to `request`, an address for another program.
    pub(super) fn app_link(&mut self, idx: usize, request: Request, by: By) {
        if idx >= self.tabs.len() { return; }
        if by == By::Redirect {
            self.load_over(idx);
            if idx == self.active { self.sync_url_field(); }
            self.request_redraw();
        }
        let Some(address) = address(&request.url) else { return self.app_link_over(idx, REFUSED) };
        // One question at a time: the page does not change it.
        if by != By::User && self.tabs[idx].app_ask.is_some() { return; }
        let front = idx == self.active && !self.in_background && !self.hidden;
        let tab = &mut self.tabs[idx];
        if by != By::User && !(front && spend_press(tab, by, &request)) {
            let mut blocked = Blocked::default();
            blocked.add(1, Some(request));
            let shown = if self.close_if_empty(idx) { self.active } else { idx };
            return self.popup_blocked(shown, blocked);
        }
        let document = tab.document;
        let Some(found) = self.programs.look(&address) else { return self.app_link_over(idx, REFUSED) };
        let link = Link { address, found, request, by, document };
        let step = first_step(&link.found, link.may_load());
        self.app_step(idx, link, step);
    }

    fn app_step(&mut self, idx: usize, link: Link, step: Step) {
        let what = match step {
            Step::Ask(name) => What::Program(name),
            Step::Store(package) => What::Store(package),
            Step::Load(url) => return self.load_instead(idx, &link, url),
            Step::Nobody => return self.app_link_over(idx, NOBODY),
            Step::Refuse => return self.app_link_over(idx, REFUSED),
        };
        self.tabs[idx].app_ask = Some(Ask { what, link, since: Instant::now() });
        if idx == self.active {
            // One question at a time: this one follows a press.
            self.dismiss_network_prompt();
            if self.page_fullscreen { self.leave_page_fullscreen(); }
            self.close_popups();
        }
        self.request_redraw();
    }

    /// Nothing was opened. (The message says nothing of the address.)
    fn app_link_over(&mut self, idx: usize, message: &str) {
        self.set_status(message);
        self.close_if_empty(idx);
        self.request_redraw();
    }

    /// Load `url` for who asked for the program, as a link of theirs: in the
    /// tab if they could have changed it, else in a new one.
    fn load_instead(&mut self, idx: usize, link: &Link, url: Url) {
        let mut request = Request::get(url).with_user_activation(false).with_referrer_policy(link.request.referrer_policy);
        request.set_client(link.request.client().clone());
        request.referer = link.request.referer.clone();
        let tab = &self.tabs[idx];
        if tab.document != link.document || !client_may_open(request.client(), &request.url) {
            return self.app_link_over(idx, NOBODY);
        }
        if matches!(link.by, By::Page | By::Redirect) || tab.for_link && tab.document == 0 {
            self.tabs[idx].page_asks = true;
            let id = self.tabs[idx].id;
            self.navigate_request(idx, request, true);
            if let Some(idx) = self.tab_index(id) { self.tabs[idx].page_asks = false; }
        } else {
            self.open_link_tab(idx, request, true);
            // (The press is spent.)
            let active = self.active;
            self.tabs[active].led = None;
        }
    }

    /// The question of the tab on screen.
    pub(super) fn app_ask(&self) -> Option<&Ask> {
        self.tab()?.app_ask.as_ref().filter(|_| self.sign_in().is_none())
    }

    fn app_ask_layout(&self) -> Option<Layout> {
        let ask = self.app_ask()?;
        let chrome = self.chrome();
        Some(layout(chrome.page_area(), chrome.s, chrome.mobile, ask.notes(self.options.private).len()))
    }

    /// Is this point of the window the browser's while it asks something?
    pub(super) fn dialog_covers(&self, x: f32, y: f32) -> bool {
        self.sign_in_covers(x, y) || self.app_ask_layout().is_some_and(|l| l.cover.contains(x, y))
    }

    pub(super) fn answer_app_ask(&mut self, open: bool) {
        let idx = self.active;
        let Some(ask) = self.tabs.get_mut(idx).and_then(|tab| tab.app_ask.take()) else { return };
        self.request_redraw();
        let started = match &ask.what {
            _ if !open => Started::Yes,
            What::Program(_) => self.programs.start(&ask.link.address),
            What::Store(package) => self.programs.start(&format!("market://details?id={package}")),
        };
        match (started, &ask.what) {
            (Started::Yes, _) => { self.close_if_empty(idx); }
            (Started::Nobody, What::Program(_)) => {
                let step = without(&ask.link.found, ask.link.may_load());
                self.app_step(idx, ask.link, step);
            }
            (Started::Nobody, What::Store(_)) => self.app_link_over(idx, NOBODY),
            (Started::Refused, _) => self.app_link_over(idx, REFUSED),
        }
    }

    /// A press in the window: true when it is the question's. Beside the
    /// panel it means no.
    pub(super) fn press_app_ask(&mut self, x: f32, y: f32, left: bool) -> bool {
        let Some(l) = self.app_ask_layout().filter(|l| l.cover.contains(x, y)) else { return false };
        let settled = self.app_ask().is_some_and(|ask| ask.since.elapsed() >= GUARD);
        if left && settled && (l.open.contains(x, y) || l.cancel.contains(x, y) || !l.panel.contains(x, y)) {
            self.answer_app_ask(l.open.contains(x, y));
        }
        true
    }

    pub(super) fn draw_app_ask(&mut self) {
        let Some(l) = self.app_ask_layout() else { return };
        let Some((title, notes)) = self.app_ask().map(|ask| (ask.title(), ask.notes(self.options.private))) else { return };
        let (s, p) = (self.chrome().s, *pal());
        let fonts = self.engine.fonts.clone();
        let canvas = &mut self.canvas;
        canvas.push_clip(l.panel);
        canvas.fill_rect(l.panel, p.notice_bg);
        canvas.fill_rect(Rect::new(l.panel.x, l.panel.bottom() - 1.0, l.panel.w, 1.0), p.separator);
        let size = 15.0 * s;
        let title = ellipsize(&fonts, self.ui_font_bold, size, &title, l.title.w);
        canvas.draw_text(&fonts, self.ui_font_bold, size, &title, l.title.x, baseline_in(&fonts, self.ui_font_bold, size, l.title), p.text);
        for (i, note) in notes.iter().enumerate() {
            let row = Rect::new(l.note.x, l.note.y + i as f32 * l.note.h, l.note.w, l.note.h);
            // The end of a host name tells whose it is.
            let note = super::auth::keep_end(note, |text| fonts.measure(self.ui_font, UI_FONT * s, text) <= row.w);
            canvas.draw_text(&fonts, self.ui_font, UI_FONT * s, &note, row.x, baseline_in(&fonts, self.ui_font, UI_FONT * s, row), p.text);
        }
        for (r, label, primary) in [(l.open, "Open", true), (l.cancel, "Cancel", false)] {
            canvas.fill_rounded_rect(r, 4.0 * s, if primary { p.accent } else { p.field_bg });
            canvas.stroke_rect(r, [1.0; 4], [p.separator; 4], [0; 4], 4.0 * s);
            draw_centered(canvas, &fonts, self.ui_font, UI_FONT * s, label, r, if primary { p.on_accent } else { p.text });
        }
        canvas.pop_clip();
    }
}

#[cfg(test)]
#[path = "app_links_tests.rs"]
mod tests;
