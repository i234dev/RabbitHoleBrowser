use super::*;
use crate::gui::content::{ContentHandle, FromContent, ToContent};
use crate::gui::snapshots::{headless_app, lock, save_png, tab};
use std::cell::RefCell;

fn u(text: &str) -> Url {
    Url::parse_absolute(text).unwrap()
}

fn found(scheme: &str) -> Found {
    Found { scheme: scheme.into(), web: None, package: None, ours: false, fallback: None, handler: Handler::Unknown }
}

/// A system that answers as it is told and writes down what it is asked.
struct Fake {
    found: RefCell<Option<Found>>,
    started: RefCell<Started>,
    asked: RefCell<Vec<String>>,
}

impl Programs for Fake {
    fn look(&self, _: &str) -> Option<Found> {
        self.found.borrow().clone()
    }
    fn start(&self, address: &str) -> Started {
        self.asked.borrow_mut().push(address.into());
        *self.started.borrow()
    }
}

/// An app with one page on screen, at https://a.test/page.
fn page(tag: &str, found: Found) -> (App, Rc<Fake>) {
    let mut app = headless_app(tag);
    let fake = Rc::new(Fake { found: RefCell::new(Some(found)), started: RefCell::new(Started::Yes), asked: RefCell::default() });
    app.programs = fake.clone();
    let idx = tab(&mut app, "A", "https://a.test/page");
    app.active = idx;
    app.tabs[idx].document = 1;
    (app, fake)
}

fn request(url: &str, from: &str) -> Request {
    Request::get(u(url)).from_client(Initiator::of(&u(from)))
}

fn from_page(url: &str) -> Request {
    request(url, "https://a.test/page")
}

fn settle(app: &mut App) {
    let idx = app.active;
    app.tabs[idx].app_ask.as_mut().unwrap().since = Instant::now().checked_sub(GUARD).unwrap();
}

fn status(app: &App) -> &str {
    app.status.as_ref().map_or("", |(text, _)| text)
}

#[test]
fn only_addresses_for_another_program_are_given_to_the_system() {
    for good in ["mailto:a@b.test", "tel:+3400", "sms:+3400?body=x", "smsto:+3400", "geo:1,2?q=x", "market://details?id=a.b", "someapp://open/it?x=1#y",
        "intent://host/path#Intent;scheme=someapp;package=a.b;end", "intent:#Intent;action=a.b.VIEW;end"] {
        assert!(taken(&u(good)), "{good}");
        assert_eq!(address(&u(good)).as_deref(), Some(good));
    }
    for web in ["https://a.test/", "http://a.test/", "about:blank", "data:text/html,x", "javascript:alert(1)", "file:///etc/hosts", "blob:https://a.test/1", "rabbithole://settings/set"] {
        assert!(!taken(&u(web)) && address(&u(web)).is_none(), "{web}");
    }
    for bad in ["content://com.example/1", "CONTENT://com.example/1", "jar:file:///x!/y", "android-app://a.b/https/x", "filesystem:https://a.test/x", "chrome://settings/", "resource://x/y"] {
        assert!(address(&u(bad)).is_none(), "{bad}");
    }
    assert!(address(&u(&format!("someapp:{}", "a".repeat(MAX_ADDRESS)))).is_none(), "too long");
}

#[test]
fn a_hostile_intent_is_refused_or_left_without_what_it_may_not_have() {
    for scheme in ["file", "content", "javascript", "JavaScript", "data", "about", "rabbithole", "jar", "intent", "android-app"] {
        assert_eq!(first_step(&Found { handler: Handler::Named("X".into()), ..found(scheme) }, true), Step::Refuse, "{scheme}");
    }
    for package in ["", "nodot", "a..b", ".a.b", "a.b.", "a.b&referrer=x", "a.b/c", "a.b c", "1a.b", "a.b\u{202e}c"] {
        assert_eq!(first_step(&Found { package: Some(package.into()), ..found("x") }, true), Step::Refuse, "{package}");
    }
    // This browser is never started, nor offered in the store.
    let ours = Found { package: Some("dev.example.browser".into()), ours: true, handler: Handler::Named("Us".into()), ..found("https") };
    assert_eq!(first_step(&ours, true), Step::Nobody);
    let web = Found { web: Some("https://a.test/x".into()), ..ours };
    assert_eq!(first_step(&web, true), Step::Load(u("https://a.test/x")));
}

#[test]
fn without_the_program_the_page_gets_its_fallback_then_the_store_then_a_message() {
    let nobody = Found { handler: Handler::Nobody, ..found("x") };
    let package = Some("com.example.app".to_string());
    let step = |fallback: &str, package: &Option<String>, may_load| first_step(&Found { fallback: Some(fallback.into()), package: package.clone(), ..nobody.clone() }, may_load);
    assert_eq!(step("https://b.test/x", &package, true), Step::Load(u("https://b.test/x")));
    assert_eq!(step("https://user:pw@b.test/x", &package, true), Step::Load(u("https://b.test/x")), "no password of the page");
    assert_eq!(step("https://b.test/x", &package, false), Step::Store("com.example.app".into()), "a sandbox");
    for bad in ["file:///etc/hosts", "javascript:alert(1)", "intent://x#Intent;end", "content://a/b", "about:home", "rabbithole://history/clear", "data:text/html,x", "/relative", "https://", ""] {
        assert_eq!(step(bad, &package, true), Step::Store("com.example.app".into()), "{bad}");
        assert_eq!(step(bad, &None, true), Step::Nobody, "{bad}");
    }
    assert_eq!(first_step(&Found { web: Some("https://c.test/".into()), ..nobody }, true), Step::Load(u("https://c.test/")));
}

#[test]
fn what_the_system_says_is_read_line_by_line() {
    let all = Found::read("someapp\n\ncom.example.app\n\nhttps://a.test/\none\nMaps\u{202e}\u{7}").unwrap();
    assert_eq!(all, Found { package: Some("com.example.app".into()), fallback: Some("https://a.test/".into()), handler: Handler::Named("Maps".into()), ..found("someapp") });
    assert_eq!(Found::read("\n\n\n\n\nnobody\n").unwrap().handler, Handler::Nobody);
    assert_eq!(Found::read("x\n\n\nours\n\nunknown\n").unwrap(), Found { ours: true, ..found("x") });
    assert_eq!(Found::read("x\n\n\n\n\none\n\u{200b} ").unwrap().handler, Handler::Unknown);
    assert!(Found::read("x\n\n\n\n\none\na\nb").is_none() && Found::read("").is_none());
    assert_eq!(shown_name(&"a".repeat(500)).unwrap().len(), MAX_NAME);
}

#[test]
fn one_press_asks_once_and_the_page_stays() {
    let _guard = lock();
    let (mut app, fake) = page("links-press", Found { handler: Handler::Named("Maps".into()), ..found("geo") });
    let id = app.tabs[0].id;
    let (handle, sent) = ContentHandle::detached(id, 1, None);
    app.tabs[0].content = Some(handle);
    app.tabs[0].presses.grant();
    let go = |app: &mut App| app.on_content(None, id, 1, FromContent::Navigate { request: from_page("geo:1,2"), push_history: true });
    go(&mut app);
    let ask = app.app_ask().unwrap();
    assert_eq!(ask.title(), "Open in Maps?");
    assert_eq!(ask.notes(false), ["Asked by https://a.test"]);
    assert_eq!(ask.notes(true).len(), 2, "a private window says so");
    assert!(fake.asked.borrow().is_empty(), "not before the user says yes");
    // The page asks for more: the question stays as it is.
    app.tabs[0].presses.grant();
    app.on_content(None, id, 1, FromContent::OpenTab(from_page("tel:1")));
    settle(&mut app);
    app.answer_app_ask(true);
    assert_eq!(*fake.asked.borrow(), ["geo:1,2"]);
    app.tabs[0].presses.forget();
    go(&mut app);
    assert!(app.app_ask().is_none() && app.popup_notice().is_some_and(|n| n.text() == "Link to an app blocked"), "one press, one program");
    assert_eq!((app.tabs.len(), app.tabs[0].history.len(), app.tabs[0].is_loading()), (1, 1, false));
    assert!(!sent().iter().any(ToContent::is_load), "the page is left alone");
}

#[test]
fn without_a_press_a_notice_leads_to_the_question() {
    let _guard = lock();
    let (mut app, fake) = page("links-notice", found("someapp"));
    for by in [By::Page, By::Tab, By::Frame, By::Redirect] {
        app.tabs[0].popup_notice = None;
        app.app_link(0, from_page("someapp://x"), by);
        assert!(app.app_ask().is_none() && app.popup_notice().is_some(), "{by:?}");
    }
    app.open_blocked_popup();
    assert_eq!(app.app_ask().unwrap().title(), "Open in another app?");
    assert!(fake.asked.borrow().is_empty());
    app.answer_app_ask(false);
    assert!(app.app_ask().is_none() && fake.asked.borrow().is_empty());
}

#[test]
fn a_press_counts_for_the_page_it_was_made_in_and_not_for_long() {
    let _guard = lock();
    let (mut app, _) = page("links-whose", found("someapp"));
    let mut asks = |by, request: Request, age: u64, activated| {
        app.tabs[0].app_ask = None;
        app.tabs[0].presses.grant();
        app.tabs[0].presses.age(Duration::from_secs(age));
        app.app_link(0, request.with_user_activation(activated), by);
        app.app_ask().is_some()
    };
    assert!(asks(By::Page, from_page("someapp:x"), 0, false));
    assert!(asks(By::Page, request("someapp:x", "https://www.a.test/frame"), 0, false), "its own site");
    assert!(!asks(By::Page, request("someapp:x", "https://b.test/"), 0, true), "another site's frame");
    assert!(!asks(By::Tab, Request::get(u("someapp:x")), 0, true), "nobody");
    assert!(asks(By::Frame, request("someapp:x", "https://b.test/"), 0, true), "the host saw its press");
    assert!(!asks(By::Page, from_page("someapp:x"), 6, false) && asks(By::Page, from_page("someapp:x"), 6, true));
    assert!(!asks(By::Page, from_page("someapp:x"), 31, true));
    // A page behind asks nothing.
    let other = tab(&mut app, "B", "https://c.test/");
    app.active = other;
    app.tabs[0].app_ask = None;
    app.tabs[0].presses.grant();
    app.app_link(0, from_page("someapp:x"), By::Page);
    assert!(app.tabs[0].app_ask.is_none() && app.tabs[0].popup_notice.is_some());
}

#[test]
fn a_redirect_has_the_press_of_its_navigation() {
    let _guard = lock();
    let (mut app, _) = page("links-led", found("someapp"));
    let mut hop = from_page("https://a.test/login");
    hop.leave_browser(&u("https://login.test/secret?token=1"), &u("someapp://back?code=1"));
    app.tabs[0].led = Some(Instant::now());
    app.tabs[0].loading = Some(u("https://login.test/"));
    app.navigate_request(0, hop.clone(), true);
    assert_eq!(app.app_ask().unwrap().notes(false), ["Asked by https://login.test"], "who redirects asks");
    assert!(!app.tabs[0].is_loading());
    app.answer_app_ask(false);
    app.navigate_request(0, hop.clone(), true);
    assert!(app.app_ask().is_none(), "spent");
    app.tabs[0].led = Instant::now().checked_sub(LINK_ACTIVATION);
    app.navigate_request(0, hop, true);
    assert!(app.app_ask().is_none(), "too old");
}

#[test]
fn a_missing_program_leads_to_the_fallback_as_a_link_of_the_page() {
    let _guard = lock();
    let (mut app, fake) = page("links-fallback", Found { fallback: Some("https://b.test/get".into()), package: Some("com.example.app".into()), ..found("someapp") });
    *fake.started.borrow_mut() = Started::Nobody;
    let (handle, sent) = ContentHandle::detached(app.tabs[0].id, 1, None);
    app.tabs[0].content = Some(handle);
    app.tabs[0].presses.grant();
    app.app_link(0, from_page("someapp:x"), By::Page);
    app.answer_app_ask(true);
    assert_eq!(app.tabs.len(), 1);
    // (With site processes the request is on its way elsewhere.)
    let request = sent().into_iter().find_map(|m| match m { ToContent::Navigate { request, .. } => Some(request), _ => None });
    if let Some(request) = request {
        assert_eq!((request.url.to_string().as_str(), request.user_activation), ("https://b.test/get", false));
        assert_eq!(*request.client(), Initiator::of(&u("https://a.test/page")));
    }
    // Another document came: it is not the one that asked.
    app.tabs[0].presses.grant();
    app.app_link(0, from_page("someapp:x"), By::Page);
    app.tabs[0].document += 1;
    app.answer_app_ask(true);
    assert_eq!(status(&app), NOBODY);
}

#[test]
fn a_missing_program_is_looked_for_in_the_store_only_if_the_user_wants() {
    let _guard = lock();
    let (mut app, fake) = page("links-store", Found { package: Some("com.example.app".into()), ..found("someapp") });
    *fake.started.borrow_mut() = Started::Nobody;
    app.tabs[0].presses.grant();
    app.app_link(0, from_page("someapp:secret"), By::Page);
    app.answer_app_ask(true);
    assert_eq!(app.app_ask().unwrap().title(), "Look for the app in the store?");
    assert_eq!(*fake.asked.borrow(), ["someapp:secret"]);
    app.answer_app_ask(true);
    assert_eq!(fake.asked.borrow()[1], "market://details?id=com.example.app");
    assert_eq!(status(&app), NOBODY, "no store: said without the address");
    *fake.found.borrow_mut() = None;
    app.tabs[0].presses.grant();
    app.app_link(0, from_page("someapp:secret"), By::Page);
    assert_eq!(status(&app), REFUSED);
}

#[test]
fn an_empty_tab_opened_for_the_link_is_closed() {
    let _guard = lock();
    for open in [true, false] {
        let (mut app, _) = page("links-empty", found("someapp"));
        let idx = tab(&mut app, "", "about:blank");
        app.tabs[idx].current_url = None;
        app.tabs[idx].for_link = true;
        app.tabs[idx].led = Some(Instant::now());
        app.active = idx;
        let mut hop = from_page("https://a.test/go");
        hop.leave_browser(&u("https://a.test/go"), &u("someapp:x"));
        app.app_link(idx, hop, By::Redirect);
        // The renderer says it has no document while the user is asked.
        app.no_document(idx);
        assert_eq!(app.tabs.len(), 2, "it holds the question");
        app.answer_app_ask(open);
        assert_eq!(app.tabs.len(), 1, "{open}");
    }
}

#[test]
fn a_press_never_reaches_the_page_under_the_question() {
    let _guard = lock();
    for (mobile, theme) in [(false, crate::settings::ThemeChoice::Light), (true, crate::settings::ThemeChoice::Dark)] {
        let (mut app, fake) = page("links-draw", Found { handler: Handler::Named("A name that is quite long for a phone".into()), ..found("geo") });
        app.force_mobile = mobile;
        app.settings.theme = theme;
        app.apply_theme();
        app.tabs[0].presses.grant();
        app.app_link(0, from_page("geo:1,2"), By::Page);
        app.paint(400, 700);
        save_png(&app.canvas, if mobile { "app-link-phone.png" } else { "app-link.png" });
        let l = app.app_ask_layout().unwrap();
        assert!(l.open.right() < l.cancel.x && l.open.x >= l.panel.x && l.cancel.bottom() <= l.panel.bottom());
        if mobile { assert!(l.open.h >= 44.0); }
        let (x, y) = (l.open.x + 5.0, l.open.y + 5.0);
        assert!(app.press_app_ask(x, y, true) && app.app_ask().is_some(), "too soon to be meant");
        assert!(app.dialog_covers(l.cover.x + 1.0, l.cover.bottom() - 1.0));
        settle(&mut app);
        assert!(app.press_app_ask(x, y, false) && app.app_ask().is_some(), "not the left button");
        assert!(app.press_app_ask(x, y, true) && app.app_ask().is_none());
        assert_eq!(fake.asked.borrow().len(), 1);
        app.tabs[0].presses.grant();
        app.app_link(0, from_page("geo:1,2"), By::Page);
        settle(&mut app);
        app.back_action();
        assert!(app.app_ask().is_none() && fake.asked.borrow().len() == 1, "back is no");
        app.settings.theme = crate::settings::ThemeChoice::Light;
        app.apply_theme();
    }
}
