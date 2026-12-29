use super::*;
use crate::gui::content::ContentHandle;
use crate::gui::snapshots::{headless_app, lock, tab};
use std::sync::mpsc::{Receiver, TryRecvError};
use AddressSpace::{Local, Loopback};

const ORIGIN: &str = "https://page.test:9443";

fn browser(name: &str) -> (App, u64) {
    let mut app = headless_app(name);
    let at = tab(&mut app, "Page", ORIGIN);
    app.active = at;
    let id = app.tabs[at].id;
    let (handle, _) = ContentHandle::detached(id, 7, None);
    app.tabs[at].content = Some(handle);
    (app, id)
}

fn ask(app: &mut App, tab: u64, epoch: u64, token: u64, space: AddressSpace) -> Receiver<bool> {
    let (reply, result) = channel();
    let q = Question { token, origin: ORIGIN.into(), space, started: Instant::now(), scope: PermissionScope::default(), reply };
    let msg = FromContent::NetworkAccess(Message::Ask(q));
    assert!(!crate::gui::ipc::codec::crosses_process(&msg));
    app.on_content(None, tab, epoch, msg);
    result
}

fn settle(app: &mut App) {
    app.network_prompt.as_mut().unwrap().painted = Instant::now().checked_sub(GUARD);
}

#[test]
fn an_explicit_choice_answers_only_the_live_requests_for_that_origin_and_space() {
    let _guard = lock();
    let (mut app, id) = browser("network-answer");
    let one = ask(&mut app, id, 7, 1, Local);
    let two = ask(&mut app, id, 7, 2, Local);
    let stopped = ask(&mut app, id, 7, 3, Local);
    app.on_network_access(id, 7, Message::Gone(3));
    assert_eq!(stopped.try_recv(), Err(TryRecvError::Disconnected));
    app.force_mobile = true;
    app.paint(360, 640);
    let l = app.network_layout();
    assert!(l.buttons[0].h >= 44.0 && l.buttons[2].right() <= l.panel.right());
    assert!(l.buttons[0].right() < l.buttons[1].x && l.buttons[1].right() < l.buttons[2].x);
    let allow = l.buttons[2];
    let (x, y) = (allow.x + 5.0, allow.y + 5.0);
    app.network_prompt.as_mut().unwrap().painted = None;
    assert!(app.press_network_prompt(x, y, true));
    assert_eq!(one.try_recv(), Err(TryRecvError::Empty));
    settle(&mut app);
    app.network_key(Some(NamedKey::Enter), false);
    assert_eq!(one.try_recv(), Err(TryRecvError::Empty));
    assert!(app.press_network_prompt(x, y, true));
    assert_eq!(one.try_recv(), Ok(true));
    assert_eq!(two.try_recv(), Ok(true));
    assert!(app.network_prompt.is_none());
    assert_eq!(ask(&mut app, id, 7, 4, Local).try_recv(), Ok(true));
    let device = ask(&mut app, id, 7, 5, Loopback);
    settle(&mut app);
    app.network_key(Some(NamedKey::Tab), false);
    app.network_key(Some(NamedKey::Tab), false);
    app.network_key(Some(NamedKey::Enter), false);
    assert_eq!(device.try_recv(), Ok(false));
    assert_eq!(app.network_permissions.get(ORIGIN, Local), Some(true));
    assert_eq!(app.network_permissions.get(ORIGIN, Loopback), Some(false));
    assert_eq!(app.network_permissions.get("https://page.test", Local), None);
    let sites = app.site_data();
    assert!(sites.iter().any(|s| s.host == "page.test" && s.network.len() == 2));
    app.clear_profile_storage(Some("page.test")).unwrap();
    assert!(app.network_permissions.list().is_empty());
}

#[test]
fn dismissed_expired_cancelled_and_unowned_questions_never_create_a_decision() {
    let _guard = lock();
    let (mut app, id) = browser("network-dismiss");
    let never = |answer: Receiver<bool>| assert_eq!(answer.try_recv(), Err(TryRecvError::Disconnected));
    never(ask(&mut app, id, 6, 1, Local));
    never(ask(&mut app, id + 1, 7, 2, Local));
    app.in_background = true;
    never(ask(&mut app, id, 7, 3, Local));
    app.in_background = false;
    let back = ask(&mut app, id, 7, 4, Local);
    app.back_action();
    never(back);
    let expired = ask(&mut app, id, 7, 5, Local);
    settle(&mut app);
    app.network_prompt.as_mut().unwrap().waiters[0].started = Instant::now().checked_sub(WAIT).unwrap();
    app.choose_network(2);
    never(expired);
    let cancelled = ask(&mut app, id, 7, 6, Local);
    settle(&mut app);
    let token = rabbithole_engine::net::CancelToken::new();
    token.cancel();
    app.network_prompt.as_mut().unwrap().waiters[0].scope.request = Some(token);
    app.choose_network(2);
    never(cancelled);
    let abandoned = ask(&mut app, id, 7, 7, Local);
    app.network_key(Some(NamedKey::Escape), false);
    never(abandoned);
    assert!(app.network_permissions.list().is_empty());
}

#[test]
fn a_popup_takes_a_snapshot_but_a_shortcut_still_belongs_to_the_live_page() {
    use rabbithole_engine::net::Initiator;
    let _guard = lock();
    let (mut app, id) = browser("network-opener");
    let authority = app.network_for_tab(id, 7);
    let page = origin_url(ORIGIN).unwrap();
    let client = Initiator::of(&page);
    authority.delivered(&page, Some("192.0.2.1".parse().unwrap()), true, true);
    let at = app.active;
    app.tabs[at].content.as_mut().unwrap().local_network = Some(authority);
    assert!(app.document_network(id, 6, &client).is_none());
    assert!(app.document_network(id + 1, 7, &client).is_none());
    assert!(app.document_network(id, 7, &Initiator::default()).is_none());
    assert!(app.document_network(id, 7, &Initiator::page("https://page.test").unwrap()).is_none());
    let shortcut = app.document_network(id, 7, &client).unwrap().clone();
    let popup = app.network_for_tab(id + 1, 8);
    popup.inherit(&shortcut);
    app.tabs[at].content = None;
    assert!(!shortcut.represents(&client));
    assert!(popup.represents(&client));
}

#[test]
fn permissions_api_reads_only_the_active_origins_eligible_decisions() {
    let _guard = lock();
    let (app, id) = browser("network-query");
    let authority = app.network_for_tab(id, 7);
    let page = origin_url(ORIGIN).unwrap();
    authority.delivered(&page, Some("192.0.2.1".parse().unwrap()), true, true);
    assert_eq!(authority.decision(ORIGIN, Local), None);
    app.network_permissions.remember(ORIGIN, Local, true).unwrap();
    app.network_permissions.remember(ORIGIN, Loopback, false).unwrap();
    assert_eq!(authority.decision(ORIGIN, Local), Some(true));
    assert_eq!(authority.decision(ORIGIN, Loopback), Some(false));
    assert_eq!(authority.decision("https://page.test", Local), Some(false));
    authority.delivered(&page, Some("192.0.2.1".parse().unwrap()), false, true);
    assert_eq!(authority.decision(ORIGIN, Local), Some(false));
    app.network_permissions.reset(ORIGIN, Loopback.feature()).unwrap();
    assert_eq!(authority.decision(ORIGIN, Loopback), None);
    assert!(app.network_prompt.is_none());
}

#[test]
fn a_silent_check_never_opens_a_prompt_and_a_lost_receiver_is_a_no() {
    let _guard = lock();
    let (app, id) = browser("network-missing-ui");
    let (tx, rx) = channel();
    let gate = Asker {
        tab: id, epoch: 7, decisions: app.network_permissions.clone(),
        sink: Arc::new(move |_, _, message| { drop(message); tx.send(()).unwrap(); }), private: false,
    };
    assert!(!gate.allows(ORIGIN, Local, false, &PermissionScope::default()));
    assert!(!gate.allows("http://insecure.test", Local, true, &PermissionScope::default()));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
    assert!(!gate.allows(ORIGIN, Local, true, &PermissionScope::default()));
    assert_eq!(rx.try_recv(), Ok(()));
    assert!(app.network_permissions.list().is_empty());
}

#[test]
fn a_question_about_another_app_and_one_about_the_network_are_never_both_on_screen() {
    use crate::gui::app_links::{By, Found, Handler, Programs, Started};
    use rabbithole_engine::net::{Request, Url};
    struct Mail;
    impl Programs for Mail {
        fn look(&self, _: &str) -> Option<Found> {
            Some(Found { scheme: "mailto".into(), web: None, package: None, ours: false, fallback: None, handler: Handler::Unknown })
        }
        fn start(&self, _: &str) -> Started { Started::Yes }
    }
    let _guard = lock();
    let (mut app, id) = browser("network-app-link");
    app.programs = std::rc::Rc::new(Mail);
    let before = ask(&mut app, id, 7, 1, Local);
    assert!(app.network_prompt.is_some());
    let mail = Request::get(Url::parse_absolute("mailto:a@b.test").unwrap());
    app.app_link(app.active, mail, By::User);
    assert!(app.app_ask().is_some() && app.network_prompt.is_none());
    assert_eq!(before.try_recv(), Err(TryRecvError::Disconnected));
    let during = ask(&mut app, id, 7, 2, Local);
    assert!(app.network_prompt.is_none());
    assert_eq!(during.try_recv(), Err(TryRecvError::Disconnected));
    app.answer_app_ask(false);
    let _after = ask(&mut app, id, 7, 3, Local);
    assert!(app.network_prompt.is_some() && app.network_permissions.list().is_empty());
}

#[test]
fn three_times_not_now_silences_an_origin_until_the_settings_or_a_new_session_say_otherwise() {
    use rabbithole_engine::net::Initiator;
    let _guard = lock();
    let (mut app, id) = browser("network-not-now");
    let page = origin_url(ORIGIN).unwrap();
    let authority = app.network_for_tab(id, 7);
    let feature = Local.feature();
    let l = |app: &App| app.network_layout().buttons[0];
    let gone = |answer: Receiver<bool>| assert_eq!(answer.try_recv(), Err(TryRecvError::Disconnected));
    // One that is taken away, or that nobody saw, does not count.
    for _ in 0..4 {
        gone({ let q = ask(&mut app, id, 7, 1, Local); app.back_action(); q });
        gone({ let q = ask(&mut app, id, 7, 1, Local); settle(&mut app); app.dismiss_network_prompt(); q });
    }
    for time in 0..3 {
        assert!(!app.network_permissions.is_silent(ORIGIN), "{time}");
        let question = ask(&mut app, id, 7, 2, Local);
        let not_now = l(&app);
        app.network_prompt.as_mut().unwrap().painted = Some(Instant::now());
        assert!(app.press_network_prompt(not_now.x + 2.0, not_now.y + 2.0, true));
        assert!(app.network_prompt.is_some(), "too early to be an answer");
        settle(&mut app);
        match time {
            0 => { app.press_network_prompt(not_now.x + 2.0, not_now.y + 2.0, true); }
            1 => app.back_action(),
            _ => app.network_key(Some(NamedKey::Escape), false),
        }
        gone(question);
    }
    for space in [Local, Loopback] {
        gone(ask(&mut app, id, 7, 3, space));
        assert!(app.network_prompt.is_none());
    }
    authority.delivered(&page, Some("192.0.2.1".parse().unwrap()), true, true);
    assert_eq!(authority.decision(ORIGIN, Local), Some(false));
    assert!(authority.represents(&Initiator::of(&page)));
    assert!(app.network_permissions.list().is_empty(), "it is no decision");
    assert_eq!(app.network_permissions.silent(), [(ORIGIN.to_string(), Local)]);
    assert!(app.site_data().iter().any(|s| s.network == [(ORIGIN.to_string(), Local, None)]));
    let restarted = Decisions::new(&app.profile, false);
    assert!(!restarted.is_silent(ORIGIN));

    app.network_permissions.allow(ORIGIN, feature).unwrap();
    assert_eq!(authority.decision(ORIGIN, Local), Some(true));
    assert_eq!(ask(&mut app, id, 7, 4, Local).try_recv(), Ok(true));
    assert!(app.network_permissions.silent().is_empty());
    assert!(app.network_permissions.allow(ORIGIN, "camera").is_err());
    app.network_permissions.reset(ORIGIN, feature).unwrap();
    let _again = ask(&mut app, id, 7, 5, Local);
    assert!(app.network_prompt.is_some());
}
