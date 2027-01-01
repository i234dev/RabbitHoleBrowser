use rabbithole_engine::net::Initiator;
use super::*;
use crate::gui::ipc::embedding::Delegation;
use rabbithole_engine::FrameContainer;
use crate::gui::ipc::policy::plan_net;
use rabbithole_engine::net::{orb, Body, CacheMode, CredentialsMode, RedirectNext, ReferrerPolicy};

const OUTER: &str = "https://outer.test";
const SITE: &str = "https://child.test";
const CHILD: &str = "https://child.test/form";
const FOREIGN: &str = "https://foreign.test/landing";

fn url(raw: &str) -> Url { Url::parse_absolute(raw).unwrap() }

fn scope() -> Scope { Scope::new(vec![SITE.into()], true) }

fn tab() -> EmbeddedTab {
    EmbeddedTab::new(Embedding {
        name: String::new(),
        partition: 13,
        ancestors: vec![SITE.into(), OUTER.into()],
        origin_sandboxed: false, sandbox_flags: 0,
        scripts_disabled: false,
        margins: Default::default(), forms_disabled: false, popups_disabled: false,
        frame_policy: Vec::new(),
        delegation: Default::default(),
    })
}

fn frame_get(raw: &str) -> Request { Request::get(url(raw)).with_dest(Destination::IFrame) }

fn frame_post() -> Request {
    Request::post(url(CHILD), Body {
        content_type: "application/x-www-form-urlencoded".into(),
        data: b"sample=trusted".to_vec(),
    }).with_dest(Destination::IFrame)
}

fn expect(tab: &EmbeddedTab, request: &Request) {
    tab.note_sent(&ToContent::Navigate { request: request.clone(), push_history: false });
}

#[test]
fn authorize_consumes_one_navigation_and_uses_the_browser_request() {
    let tab = tab();
    assert_eq!(tab.top().unwrap().origin(), OUTER);
    let mut trusted = frame_post();
    trusted.set_client(Initiator::of(&url(OUTER)));
    trusted.referer = Some(url(OUTER));
    trusted.referrer_policy = ReferrerPolicy::Origin;
    trusted.cache = CacheMode::NoStore;
    expect(&tab, &trusted);

    assert!(tab.authorized(&frame_get(CHILD)).is_err());
    let mut candidate = trusted.clone();
    candidate.url = url(FOREIGN);
    assert!(tab.authorized(&candidate).is_err());
    candidate.url = trusted.url.clone();
    candidate.dest = Destination::Document;
    assert!(tab.authorized(&candidate).is_err());

    candidate.dest = Destination::IFrame;
    candidate.body.as_mut().unwrap().data = b"sample=changed".to_vec();
    candidate.set_client(Initiator::of(&url(FOREIGN)));
    candidate.referer = Some(url(FOREIGN));
    candidate.headers.push(("Cookie".into(), "fixture=changed".into()));
    candidate.cache = CacheMode::Default;
    candidate.follow_redirects = false;
    let used = tab.authorized(&candidate).unwrap();
    assert_eq!(used.url, trusted.url);
    assert_eq!(used.method, "POST");
    assert_eq!(used.body.clone().unwrap().data.as_slice(), b"sample=trusted");
    assert_eq!(used.client(), trusted.client());
    assert_eq!(used.referer, trusted.referer);
    assert_eq!(used.referrer_policy, ReferrerPolicy::Origin);
    assert_eq!(used.cache, CacheMode::NoStore);
    assert!(used.headers.is_empty() && used.follow_redirects);
    assert!(tab.authorized(&candidate).is_err());
}

#[test]
fn approval_is_one_commit_and_cleared_on_stop_or_replacement() {
    let tab = tab();
    let request = frame_get(CHILD);
    let fragment = url(&format!("{CHILD}#section"));
    assert!(!tab.take_commit(&request.url));
    expect(&tab, &request);
    assert!(tab.authorized(&request).is_ok());
    tab.approve(&request.url, &[]).unwrap();
    assert!(tab.take_commit(&fragment));
    assert!(!tab.take_commit(&request.url));

    expect(&tab, &request);
    assert!(tab.authorized(&request).is_ok());
    tab.approve(&request.url, &[]).unwrap();
    assert!(!tab.take_commit(&url(FOREIGN)));
    assert!(!tab.take_commit(&request.url));

    expect(&tab, &request);
    tab.note_sent(&ToContent::Stop);
    assert!(tab.authorized(&request).is_err());
    expect(&tab, &request);
    assert!(tab.authorized(&request).is_ok());
    tab.approve(&request.url, &[]).unwrap();
    expect(&tab, &request);
    assert!(!tab.take_commit(&request.url));
}

#[test]
fn csp_and_xfo_check_the_outer_ancestor_before_approving() {
    let child = url(CHILD);
    for (name, value) in [
        ("Content-Security-Policy", "frame-ancestors 'none'"),
        ("Content-Security-Policy", "frame-ancestors 'self'"),
        ("X-Frame-Options", "DENY"),
        ("X-Frame-Options", "SAMEORIGIN"),
    ] {
        let tab = tab();
        let request = frame_get(CHILD);
        expect(&tab, &request);
        tab.authorized(&request).unwrap();
        assert!(tab.approve(&child, &[(name.into(), value.into())]).is_err(), "allowed {value}");
        assert!(!tab.take_commit(&child));
    }
    let tab = tab();
    let headers = vec![
        ("Content-Security-Policy".into(), format!("frame-ancestors {SITE} {OUTER}")),
        ("Content-Security-Policy-Report-Only".into(), "frame-ancestors 'none'".into()),
    ];
    let request = frame_get(CHILD);
    expect(&tab, &request);
    tab.authorized(&request).unwrap();
    tab.approve(&child, &headers).unwrap();
    assert!(tab.take_commit(&child));
}

#[test]
fn parent_frame_policy_stops_a_redirect_before_the_handoff() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut tab = tab();
    tab.params.frame_policy = vec!["'self'".into()];
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let mut request = frame_get(CHILD);
    request.redirect_handoff = Some(RedirectHandoff(Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        false
    })));
    tab.guard_redirects(&mut request);
    let redirect = request.redirect_handoff.unwrap();
    assert!(!(redirect.0)(&RedirectNext { status: 302, request: frame_get(CHILD) }));
    assert!((redirect.0)(&RedirectNext { status: 302, request: frame_get(FOREIGN) }));
    assert_eq!(seen.load(Ordering::Relaxed), 1);
    expect(&tab, &frame_get(CHILD));
    tab.authorized(&frame_get(CHILD)).unwrap();
    assert!(tab.approve(&url(FOREIGN), &[]).is_err());
    assert!(!tab.take_commit(&url(FOREIGN)));
}

#[test]
fn local_frame_redirect_stops_before_foreign_get_and_reports_it_once() {
    let mut plan = plan_net(frame_get(CHILD), &scope()).unwrap();
    let boundary = Boundary::install(scope(), &mut plan, false).unwrap();
    let handoff = plan.request.redirect_handoff.as_ref().unwrap();
    let same_site = frame_get("https://sub.child.test/other");
    assert!(!(handoff.0)(&RedirectNext { status: 302, request: same_site.clone() }));
    assert!(boundary.allows_chain(&same_site.url, &[url(CHILD)]));

    let foreign = frame_get(FOREIGN);
    assert!((handoff.0)(&RedirectNext { status: 302, request: foreign.clone() }));
    assert!(!boundary.allows_chain(&foreign.url, &[url(CHILD)]));
    assert!(!boundary.allows_chain(&url(CHILD), &[foreign.url]));
    let error = boundary.redirect_error(FetchError::Other("stopped".into()));
    assert!(matches!(error, FetchError::Other(message) if message == format!("{}{FOREIGN}", rabbithole_engine::REMOTE_FRAME_REDIRECT)));
    assert!(matches!(boundary.redirect_error(FetchError::Other("again".into())), FetchError::Other(message) if message == "again"));
}

#[test]
fn a_frame_redirect_to_another_program_is_reported_and_a_pages_is_left_to_its_watcher() {
    const APP: &str = "intent://back#Intent;scheme=someapp;end";
    let mut plan = plan_net(frame_get(CHILD), &scope()).unwrap();
    let boundary = Boundary::install(scope(), &mut plan, false).unwrap();
    let handoff = plan.request.redirect_handoff.as_ref().unwrap();
    assert!((handoff.0)(&RedirectNext { status: 302, request: frame_get(APP) }));
    let error = boundary.redirect_error(FetchError::Other("stopped".into()));
    assert!(matches!(error, FetchError::Other(message) if message == format!("{}{APP}", rabbithole_engine::REMOTE_FRAME_REDIRECT)));
    let mut page = plan_net(Request::get(url(CHILD)).with_dest(Destination::Document), &scope()).unwrap();
    Boundary::install(scope(), &mut page, false).unwrap();
    assert!(!(page.request.redirect_handoff.unwrap().0)(&RedirectNext { status: 302, request: frame_get(APP) }));
}

#[test]
fn local_post_redirect_and_unwatched_main_frame_cannot_request_a_handoff() {
    let mut plan = plan_net(frame_post(), &scope()).unwrap();
    let boundary = Boundary::install(scope(), &mut plan, false).unwrap();
    let handoff = plan.request.redirect_handoff.as_ref().unwrap();
    assert!((handoff.0)(&RedirectNext { status: 303, request: frame_get(FOREIGN) }));
    assert!(matches!(boundary.redirect_error(FetchError::Other("stopped".into())), FetchError::Other(message) if message == "stopped"));
    let mut main = plan_net(frame_get(CHILD), &scope()).unwrap();
    assert!(Boundary::install(scope(), &mut main, true).is_err());
    let mut outside = plan_net(frame_get(FOREIGN), &scope()).unwrap();
    assert!(Boundary::install(scope(), &mut outside, false).is_err());
}

#[test]
fn forged_initiator_and_headers_cannot_change_opaque_response_classification() {
    let mut request = Request::get(url(FOREIGN)).with_dest(Destination::Image)
        .with_mode(RequestMode::NoCors, CredentialsMode::Include);
    request.set_client(Initiator::of(&url(FOREIGN)));
    request.referer = Some(url(FOREIGN));
    request.headers = vec![
        ("Cookie".into(), "fixture=1".into()),
        ("Origin".into(), "https://foreign.test".into()),
        ("Referer".into(), "https://foreign.test/private".into()),
        ("Host".into(), "foreign.test".into()),
        ("Sec-Fetch-Site".into(), "same-origin".into()),
        ("Proxy-Authorization".into(), "fixture".into()),
        ("Authorization".into(), "fixture".into()),
        ("Range".into(), "bytes=0-63".into()),
    ];
    let mut plan = plan_net(request, &scope()).unwrap();
    assert!(!plan.credentials);
    Boundary::install(scope(), &mut plan, false).unwrap();
    let request = plan.request;
    assert_eq!(request.client().creator().unwrap().origin(), SITE);
    assert!(request.referer.is_none());
    assert_eq!(request.credentials, CredentialsMode::Omit);
    assert_eq!(request.cache, CacheMode::NoStore);
    assert_eq!(request.headers.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Range"]);
    let meta = orb::Meta {
        mode: request.mode,
        dest: request.dest,
        client: request.client(),
        url_list: &[request.url.clone()],
        status: 200,
        headers: &[("content-type".into(), "text/html".into()), ("x-content-type-options".into(), "nosniff".into())],
    };
    assert!(orb::applies(&meta));
    let body = std::io::Cursor::new(b"<!doctype html><title>Fixture</title>".as_slice());
    assert!(matches!(orb::gate(&meta, Box::new(body), false), Err(orb::GateError::Blocked(_))));
}

#[test]
fn opaque_frame_requests_keep_no_site_authority() {
    let scope = Scope::opaque_frame(SITE.into());
    let mut nav = plan_net(frame_post().from_client(Initiator::of(&url(OUTER))), &scope).unwrap();
    nav.request.redirect_handoff = Some(RedirectHandoff(Arc::new(|_| false)));
    assert!(Boundary::install(scope.clone(), &mut nav, false).is_err());
    let boundary = Boundary::install(scope.clone(), &mut nav, true).unwrap();
    assert!(boundary.allows_chain(&url(CHILD), &[url(SITE)]));
    assert!(!boundary.allows_chain(&url(CHILD), &[url(FOREIGN)]));
    assert!(matches!(nav.request.client(), Initiator::Opaque(Some(u)) if u.origin() == OUTER));
    assert!(!nav.credentials);

    let mut fetch = Request::get(url(CHILD)).with_dest(Destination::Empty)
        .with_mode(RequestMode::Cors, CredentialsMode::Include).from_client(Initiator::of(&url(CHILD)));
    fetch.headers = vec![("Cookie".into(), "fixture=1".into()), ("Authorization".into(), "fixture".into()),
        ("Origin".into(), SITE.into()), ("Proxy-Authorization".into(), "fixture".into())];
    let mut plan = plan_net(fetch, &scope).unwrap();
    Boundary::install(scope.clone(), &mut plan, false).unwrap();
    assert!(!plan.credentials && plan.request.headers.is_empty());
    assert_eq!(plan.request.credentials, CredentialsMode::Omit);
    assert_eq!(plan.request.client().origin().as_deref(), Some("null"));
    assert_eq!(plan.request.client().creator().unwrap().origin(), SITE);
    let redirect = plan.request.redirect_handoff.unwrap();
    assert!(!(redirect.0)(&RedirectNext { status: 302, request: frame_get(FOREIGN) }));
    assert!((redirect.0)(&RedirectNext { status: 302, request: frame_get("https://user@child.test/") }));

    let socket = url("wss://other.test/channel");
    let (client, credentials) = crate::gui::ipc::policy::plan_websocket(&socket, &[], &Initiator::Browser, &scope).unwrap();
    assert!(!credentials && matches!(client, Initiator::Opaque(_)));
    assert!(socket_allowed(&scope, &socket, &[], &client));
    assert!(!socket_allowed(&scope, &socket, &[], &Initiator::of(&url(SITE))));
}

#[test]
fn gate_rejects_embedded_authority_and_malformed_content_type() {
    let request = Request::get(url("https://user:password@child.test/")).with_dest(Destination::Image);
    let mut plan = plan_net(request, &scope()).unwrap();
    assert!(Boundary::install(scope(), &mut plan, false).is_err());
    let mut request = frame_post();
    request.body.as_mut().unwrap().content_type = "text/plain\r\nX-Forged: 1".into();
    let mut plan = plan_net(request, &scope()).unwrap();
    assert!(Boundary::install(scope(), &mut plan, false).is_err());
    let request = Request::get(url(CHILD)).with_dest(Destination::Image)
        .with_mode(RequestMode::Navigate, CredentialsMode::Include);
    let mut plan = plan_net(request, &scope()).unwrap();
    assert!(Boundary::install(scope(), &mut plan, false).is_err());
}

#[test]
fn only_the_broker_reports_browser_redirects() {
    use crate::gui::content::FromContent;
    use rabbithole_engine::net::NavigationRedirectContext;
    let mut request = frame_post();
    assert!(renderer_event_allowed(&FromContent::Navigate { request: request.clone(), push_history: false }));
    request.navigation_redirect = Some(NavigationRedirectContext::from_parts("same-site", true));
    assert!(!renderer_event_allowed(&FromContent::Navigate { request, push_history: false }));
}

#[test]
fn renderer_sees_only_site_preferences_and_no_download_path() {
    use crate::autocookies::SiteRule;
    let mut original = crate::gui::content::ContentSettings::new(true, true, true);
    original.download_dir = "/private/app/downloads".into();
    for host in ["child.test", "other.test", "child.test.foreign.test"] {
        original.adblock_allowed.insert(host.into());
        original.overlays.insert(host.into(), format!("{host}##.wall\n"));
        original.consent.sites.insert(format!("sub.{host}"), SiteRule::Never);
    }
    let allowed = settings_for_site(original.clone(), Some(SITE));
    assert!(allowed.download_dir.as_os_str().is_empty());
    assert_eq!(allowed.adblock_allowed.iter().collect::<Vec<_>>(), ["child.test"]);
    assert_eq!(allowed.overlays.into_iter().collect::<Vec<_>>(), [("child.test".to_string(), "child.test##.wall\n".to_string())]);
    assert_eq!(allowed.consent.sites.keys().collect::<Vec<_>>(), ["sub.child.test"]);
    assert_eq!(original.consent.sites.len(), 3);
    for key in [None, Some("internal:"), Some("file://"), Some("opaque:")] {
        let other = settings_for_site(original.clone(), key);
        assert!(other.adblock_allowed.is_empty() && other.consent.sites.is_empty() && other.overlays.is_empty());
    }
}

#[test]
fn validate_browser_transport_before_sending_requests() {
    for method in ["CONNECT", "Trace", "track"] {
        let request = Request::new(method, url(CHILD));
        let mut plan = plan_net(request, &scope()).unwrap();
        assert!(clean_transport(&mut plan).is_err());
    }
    for (name, value) in [("", "v"), ("Invalid Name", "v"), ("X-Name", "bad\nvalue"), ("Name", "a\0b")] {
        let mut request = Request::get(url(CHILD));
        request.headers.push((name.into(), value.into()));
        let mut plan = plan_net(request, &scope()).unwrap();
        assert!(clean_transport(&mut plan).is_err());
    }
    let mut request = Request::get(url(CHILD));
    request.headers = vec![("Cookie".into(), "test=1".into()), ("Origin".into(), OUTER.into()),
        ("Host".into(), "child.test".into()), ("X-Allowed".into(), "value".into())];
    let mut plan = plan_net(request, &scope()).unwrap();
    clean_transport(&mut plan).unwrap();
    assert_eq!(plan.request.headers, vec![("X-Allowed".into(), "value".into())]);
}

#[test]
fn websocket_handshake_requires_the_authenticated_site_and_valid_protocols() {
    let own = url(CHILD);
    let endpoint = url("wss://other.test/channel");
    assert!(socket_allowed(&scope(), &endpoint, &["json.v2".into()], &Initiator::of(&own)));
    assert!(!socket_allowed(&scope(), &endpoint, &[], &Initiator::default()));
    assert!(!socket_allowed(&scope(), &endpoint, &[], &Initiator::of(&url(FOREIGN))));
    assert!(!socket_allowed(&scope(), &endpoint, &["invalid token".into()], &Initiator::of(&own)));
    assert!(!socket_allowed(&scope(), &url("wss://user@other.test/"), &[], &Initiator::of(&own)));
    assert!(!socket_allowed(&scope(), &url("wss://other.test/#invalid"), &[], &Initiator::of(&own)));
}

#[test]
fn a_socket_goes_only_to_a_canonical_address_on_an_open_port() {
    let client = Initiator::of(&url(CHILD));
    let endpoint = url("wss://other.test/x?y");
    let allowed = |change: &dyn Fn(&mut Url)| { let mut to = endpoint.clone(); change(&mut to); socket_allowed(&scope(), &to, &[], &client) };
    assert!(allowed(&|_| ()));
    assert!(allowed(&|to| to.port = Some(8443)));
    for text in ["ws://127.0.0.1:9000/", "wss://[2001:db8::1]:8443/s?a=b%20c&d=\u{e9}|[x]", "wss://b\u{fc}cher.test/\u{fc} x?t=a+b'c", "wss://a.test:443//x//", "ws://a.test"] {
        assert!(socket_allowed(&scope(), &url(text), &[], &client), "{text}");
    }
    for path in ["", "x", "/x y", "/x\r\ny", "/x?y", "/x#y"] { assert!(!allowed(&|to| to.path = path.into()), "{path:?}"); }
    for query in ["x y", "x\ny", "x#y"] { assert!(!allowed(&|to| to.query = Some(query.into())), "{query:?}"); }
    for host in ["other.test/x", "other.test ", "other.test\r\n", "u@other.test", "OTHER.test"] { assert!(!allowed(&|to| to.host = host.into()), "{host:?}"); }
    assert!(!allowed(&|to| to.opaque_path = true));
    for port in [25, 443, 6667] { assert!(!allowed(&|to| to.port = Some(port)), "{port}"); }
}

#[test]
fn a_stopped_or_blocked_fetch_cannot_grant_a_late_commit() {
    let child = url(CHILD);
    let request = frame_get(CHILD);
    let tab = tab();
    assert!(tab.approve(&child, &[]).is_err());
    for terminating in [ToContent::Stop, ToContent::Shutdown] {
        expect(&tab, &request);
        tab.authorized(&request).unwrap();
        tab.note_sent(&terminating);
        assert!(tab.approve(&child, &[]).is_err());
        assert!(!tab.take_commit(&child));
    }
    expect(&tab, &request);
    tab.authorized(&request).unwrap();
    assert!(tab.approve(&child, &[("X-Frame-Options".into(), "DENY".into())]).is_err());
    assert!(tab.approve(&child, &[]).is_err());
    assert!(!tab.take_commit(&child));
}

/// The frame at `ancestors` in an owner the browser knows as `owner`, which
/// reports these container attributes.
fn delegating(owner: Sender, allow: &str, allowfullscreen: bool) -> EmbeddedTab {
    let mut tab = tab();
    tab.params.ancestors = vec![OUTER.into()];
    tab.params.delegation = Delegation {
        owner,
        containers: vec![FrameContainer {
            allow: Some(allow.into()), allowfullscreen, declared_origin: SITE.into(), header: None,
        }],
    };
    tab
}

fn owner(header: Option<&str>) -> Sender {
    Sender { granted: ALL_FEATURES, header: header.map(str::to_string) }
}

fn has(set: FeatureSet, feature: &str) -> bool {
    set & rabbithole_engine::feature_bit(feature).unwrap().0 != 0
}

fn respond(tab: &EmbeddedTab, to: &str, headers: &[(String, String)]) -> FeatureSet {
    let request = frame_get(to);
    expect(tab, &request);
    tab.authorized(&request).unwrap();
    tab.approve(&request.url, headers).unwrap()
}

#[test]
fn opaque_frames_apply_response_policies_without_claiming_the_url_origin() {
    let sandbox = [("Content-Security-Policy".into(), "sandbox allow-scripts".into())];
    let regular = tab();
    let request = frame_get(CHILD);
    expect(&regular, &request);
    regular.authorized(&request).unwrap();
    assert!(regular.approve(&request.url, &sandbox).is_err());
    let mut child = delegating(owner(None), "camera https://child.test", false);
    child.params.origin_sandboxed = true;
    child.params.delegation.containers[0].declared_origin = "null".into();
    let granted = respond(&child, CHILD, &sandbox);
    assert!(!has(granted, "camera"));
    assert!(child.take_commit(&request.url));
    assert!(!child.take_commit(&request.url));
    for (name, value) in [
        ("Content-Security-Policy", "frame-ancestors 'none'"),
        ("X-Frame-Options", "DENY"),
    ] {
        expect(&child, &request);
        child.authorized(&request).unwrap();
        assert!(child.approve(&request.url, &[(name.into(), value.into())]).is_err());
        assert!(!child.take_commit(&request.url));
    }
}

#[test]
fn the_browser_decides_an_embedded_documents_features_at_approval() {
    let allow = "autoplay; camera; microphone";
    let tab = delegating(owner(Some("microphone=()")), allow, true);
    assert_eq!(tab.sender(), Sender::default());
    let set = respond(&tab, CHILD, &[]);
    assert!(has(set, "autoplay") && has(set, "camera") && has(set, "fullscreen"));
    assert!(!has(set, "microphone") && !has(set, "geolocation"));
    assert_eq!(tab.sender(), Sender { granted: set, header: None });
    // Redirected or navigated to another site: a bare entry stays behind.
    let set = respond(&delegating(owner(None), allow, true), FOREIGN, &[]);
    assert!(!has(set, "autoplay") && !has(set, "camera") && has(set, "fullscreen"));
    // The child's own header is what it may pass on further.
    let tab = delegating(owner(None), allow, false);
    respond(&tab, CHILD, &[("Permissions-Policy".into(), "camera=()".into())]);
    assert_eq!(tab.sender().header.as_deref(), Some("camera=()"));
    // An owner without the features, or a report that does not add up.
    let lying = "camera *; fullscreen *";
    assert_eq!(respond(&delegating(Sender::default(), lying, true), CHILD, &[]), 0);
    let mut tab = delegating(owner(None), lying, true);
    tab.params.delegation.containers.clear();
    assert_eq!(respond(&tab, CHILD, &[]), 0);
    let mut tab = delegating(owner(None), lying, true);
    let extra = tab.params.delegation.containers[0].clone();
    tab.params.delegation.containers.push(extra);
    assert_eq!(respond(&tab, CHILD, &[]), 0);
}

#[test]
fn only_the_initial_blank_of_a_popup_inherits_network_provenance() {
    let blank = url("about:blank");
    let mut popup = DocumentPolicy::default();
    assert!(popup.commit(&blank, true));
    assert!(!popup.commit(&blank, true));
    let mut other = DocumentPolicy::default();
    assert!(!other.commit(&blank, false));
    let mut page = DocumentPolicy::default();
    page.delivered(&url(CHILD), &[]);
    assert!(page.commit(&url(CHILD), true));
    assert!(!page.commit(&blank, true));
}

#[test]
fn the_owners_header_is_the_one_the_browser_delivered() {
    let header = [("permissions-policy".to_string(), "camera=()".to_string())];
    let mut record = DocumentPolicy::default();
    assert_eq!(record.sender(), owner(None));
    record.delivered(&url(CHILD), &header);
    assert_eq!(record.sender(), owner(None), "not committed yet");
    // Whatever URL the renderer says it committed.
    assert!(!record.commit(&url(FOREIGN), false));
    assert_eq!(record.sender(), owner(Some("camera=()")));
    // A document the broker did not deliver keeps it only on the same origin.
    assert!(!record.commit(&url("https://foreign.test/other"), false));
    assert_eq!(record.sender(), owner(Some("camera=()")));
    assert!(!record.commit(&url(CHILD), false));
    assert_eq!(record.sender(), owner(None));
}

#[test]
fn only_a_granted_document_may_cover_the_screen() {
    let tab = delegating(owner(None), "", true);
    assert!(!tab.may_fullscreen(), "nothing before a response");
    respond(&tab, CHILD, &[]);
    assert!(tab.may_fullscreen());
    respond(&tab, CHILD, &[("Permissions-Policy".into(), "fullscreen=()".into())]);
    assert!(!tab.may_fullscreen());
    let tab = delegating(owner(None), "fullscreen", false);
    respond(&tab, CHILD, &[]);
    assert!(tab.may_fullscreen());
    respond(&tab, FOREIGN, &[]);
    assert!(!tab.may_fullscreen(), "another site");
    for refused in [delegating(owner(Some("fullscreen=()")), "fullscreen *", true), delegating(Sender::default(), "fullscreen *", true)] {
        respond(&refused, CHILD, &[]);
        assert!(!refused.may_fullscreen());
    }
}

#[test]
fn a_document_cannot_take_from_the_policy_it_was_delivered_with() {
    let own = |csp: &[(&str, bool)]| WindowPolicy { csp: csp.iter().map(|(policy, report)| (policy.to_string(), *report)).collect(), ..Default::default() };
    let header = [
        ("Content-Security-Policy".to_string(), "script-src 'self', img-src 'none'".to_string()),
        ("Content-Security-Policy-Report-Only".to_string(), "font-src 'none'".to_string()),
        ("Referrer-Policy".to_string(), "same-origin".to_string()),
    ];
    let known = own(&[("script-src 'self'", false), ("img-src 'none'", false), ("font-src 'none'", true)]).csp;
    let mut record = DocumentPolicy::default();
    assert_eq!(record.window(&url(CHILD)), WindowPolicy::default());
    record.delivered(&url(CHILD), &header);
    // (It starts before its commit.)
    for committed in [false, true] {
        if committed { record.commit(&url(CHILD), false); }
        let policy = record.window(&url(CHILD));
        assert_eq!((&policy.csp, policy.referrer), (&known, Some(ReferrerPolicy::SameOrigin)));
        // It says nothing, less, the same with another kind, or more.
        for (says, more) in [(&[][..], None), (&[("img-src 'none'", false)][..], None), (&[("script-src 'self'", true), ("font-src 'none'", false)][..], Some(2)), (&[("style-src 'self'", false)][..], Some(1))] {
            let mut policy = policy.clone();
            policy.add(own(says));
            assert_eq!(policy.csp[..known.len()], known[..], "{says:?}");
            assert_eq!(policy.csp.len(), known.len() + more.unwrap_or(0), "{says:?}");
        }
        // More than fits closes it.
        let many: Vec<String> = (0..200).map(|n| format!("img-src https://{n}.test")).collect();
        let mut policy = policy.clone();
        policy.add(WindowPolicy { csp: many.into_iter().map(|p| (p, false)).collect(), ..Default::default() });
        assert!(policy.csp.len() < 80 && policy.csp.last().unwrap() == &("default-src 'none'".to_string(), false));
    }
    // Another address of its origin, without a delivery, is under it too; another origin is not.
    assert_eq!(record.window(&url("https://child.test/other")).csp, known);
    assert_eq!(record.window(&url(FOREIGN)), WindowPolicy::default());
}

#[test]
fn a_document_that_does_not_say_it_is_there_opens_windows_under_its_policy() {
    let header = |policy: &str| vec![("content-security-policy".to_string(), policy.to_string()), ("content-type".to_string(), "text/html".to_string())];
    let texts = |record: &DocumentPolicy| record.asking().csp.into_iter().map(|(text, _)| text).collect::<Vec<_>>();
    let mut record = DocumentPolicy::default();
    record.delivered(&url(CHILD), &header("img-src 'none'"));
    assert_eq!(texts(&record), ["img-src 'none'"], "delivered, and silent");
    // A blank document does not speak for it.
    record.window(&url("about:blank"));
    assert_eq!(texts(&record), ["img-src 'none'"]);
    record.window(&url(CHILD));
    assert!(texts(&record).is_empty(), "the window has it already");
    record.commit(&url(CHILD), false);
    assert_eq!(texts(&record), ["img-src 'none'"]);
    // The next one, while either may be asking, and once it has spoken.
    record.delivered(&url(CHILD), &header("font-src 'none'"));
    assert_eq!(texts(&record), ["img-src 'none'", "font-src 'none'"]);
    record.window(&url(CHILD));
    assert!(texts(&record).is_empty());
    record.commit(&url(CHILD), false);
    assert_eq!(texts(&record), ["font-src 'none'"]);
    // A file to save changes nothing for the page that stays.
    let mut file = header("sandbox");
    file.push(("content-disposition".into(), "attachment".into()));
    record.delivered(&url(CHILD), &file);
    assert_eq!(texts(&record), ["font-src 'none'"]);
    // Nor for one of its origin that starts without a response.
    assert_eq!(record.window(&url("https://child.test/other")).csp, [("font-src 'none'".to_string(), false)]);
    record.commit(&url("https://child.test/other"), false);
    assert_eq!(texts(&record), ["font-src 'none'"]);
}
