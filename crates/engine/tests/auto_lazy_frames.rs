//! Automatic lazy start of far-away cross-origin frames (generic local pages).
use rabbithole_engine::{Engine, Page, Viewport, REMOTE_FRAME_REDIRECT};
use rabbithole_engine::net::{
    BrokeredResponse, BrokeredSocket, Destination, FetchError, NetworkBroker, RedirectCheck,
    Request, Response, ResponseType, Url,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 420., height: 260. };
const OWNER: &str = "https://owner.test";
const CHILD: &str = "https://child.test";

#[derive(Default)]
struct Broker { site: String, requests: Mutex<Vec<String>> }

impl NetworkBroker for Broker {
    fn run(&self, req: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
        // Record document loads, and any unauthorized request even if it is
        // for a subresource. A same-site favicon is routine loader work.
        if matches!(req.dest, Destination::Document | Destination::IFrame | Destination::Frame)
            || req.url.path == "/probe" || rabbithole_engine::net::site_key(&req.url) != self.site {
            self.requests.lock().unwrap().push(req.url.to_string());
        }
        if req.url.path == "/redirect" {
            return Err(FetchError::Other(format!("{REMOTE_FRAME_REDIRECT}{CHILD}/after")));
        }
        let url = if req.url.path == "/foreign-head" { url(CHILD) } else { req.url.clone() };
        Ok(BrokeredResponse {
            peer: None,
            url: url.clone(), status: 200, reason: None,
            headers: vec![("content-type".into(), "text/html".into())],
            content_length: None, kind: ResponseType::Basic, url_list: vec![url],
            opaque: false, raw_head: None, abort: None,
            body: Box::new(std::io::Cursor::new(b"<body>local".to_vec())),
        })
    }

    fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("unexpected local file") }
    fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> {
        panic!("unexpected socket")
    }
}

fn url(input: &str) -> Url { Url::parse_absolute(input).unwrap() }

fn isolated(site: &str) -> (Engine, Arc<Broker>) {
    let mut engine = Engine::new_bundled_fonts_only();
    let broker = Arc::new(Broker { site: site.into(), ..Default::default() });
    engine.loader.fetcher.network_broker = Some(broker.clone());
    engine.isolate_frames(site.into());
    (engine, broker)
}

fn wait(engine: &Engine, page: &mut Page, ready: impl Fn(&Page) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        engine.tick(page);
        engine.flush_display_list(page);
        if ready(page) { return; }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for frame transition: {:?}", page.remote_frames());
}


fn check(engine: &Engine, page: &mut Page, js: &str) {
    assert_eq!(engine.eval_in_page(page, js), "true", "{js}");
}

const FRAME: &str = "display:block;width:300px;height:600px;border:0";

fn page_with(engine: &mut Engine, frames: &str) -> Page {
    engine.load_html(&format!("<style>*{{margin:0}}</style>{frames}"), url(OWNER), VIEW)
}

fn ten_frames(attr: &str) -> String {
    (0..10).map(|i| format!("<iframe {attr} style='{FRAME}' src='https://child.test/{i}'></iframe>")).collect()
}

fn settle(engine: &Engine, page: &mut Page) {
    for _ in 0..30 {
        engine.tick(page);
        engine.flush_display_list(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn far_cross_origin_frames_start_only_when_near_the_viewport() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &ten_frames(""));
    wait(&engine, &mut page, |p| !p.remote_frames().is_empty());
    settle(&engine, &mut page);
    // Frames at 0, 600 and 1200 px are within 1250 px of the 260 px viewport.
    assert_eq!(page.remote_frames().len(), 3);
    engine.set_page_scroll(&mut page, 0.0, 2400.0);
    settle(&engine, &mut page);
    assert_eq!(page.remote_frames().len(), 7);
    assert_eq!(engine.eval_in_page(&mut page, "String(document.querySelectorAll('iframe').length)"), "'10'");
}

#[test]
fn eager_and_explicit_lazy_frames_keep_their_meaning() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &ten_frames("loading=eager"));
    wait(&engine, &mut page, |p| p.remote_frames().len() == 10);
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &ten_frames("loading=lazy"));
    settle(&engine, &mut page);
    assert_eq!(page.remote_frames().len(), 3);
}

#[test]
fn small_hidden_and_load_observed_frames_are_never_deferred() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &format!(
        "<div style='height:4000px'></div>\
         <iframe style='display:block;width:8px;height:8px' src='https://child.test/tiny'></iframe>\
         <iframe style='display:none' src='https://child.test/none'></iframe>\
         <iframe onload='1' style='{FRAME}' src='https://child.test/observed'></iframe>\
         <iframe style='{FRAME}' src='https://child.test/plain'></iframe>"));
    wait(&engine, &mut page, |p| p.remote_frames().len() >= 3);
    settle(&engine, &mut page);
    let paths: Vec<String> = page.remote_frames().iter().map(|f| f.request.url.path.clone()).collect();
    assert_eq!(paths, ["/tiny", "/none", "/observed"]);
}

#[test]
fn messages_to_a_deferred_frame_start_it_and_all_arrive_in_order_after_its_load() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &format!(
        "<div style='height:4000px'></div><iframe style='{FRAME}' src='https://child.test/far'></iframe>"));
    settle(&engine, &mut page);
    assert!(page.remote_frames().is_empty());
    check(&engine, &mut page, "var f=frames[0];f.postMessage(1,'https://child.test');f.postMessage(2,'https://child.test');f.postMessage(3,'https://child.test');true");
    wait(&engine, &mut page, |p| p.remote_frames().len() == 1);
    assert!(engine.take_remote_messages().is_empty(), "held until the document has loaded");
    // A message posted while the frame loads waits too.
    check(&engine, &mut page, "frames[0].postMessage(4,'https://child.test');true");
    settle(&engine, &mut page);
    assert!(engine.take_remote_messages().is_empty());
    let frame = page.remote_frames().remove(0);
    engine.remote_frame_loaded(&mut page, frame.id, frame.navigation);
    settle(&engine, &mut page);
    let messages = engine.take_remote_messages();
    let data: Vec<&str> = messages.iter().map(|m| m.data.as_str()).collect();
    assert_eq!(data.len(), 4, "{data:?}");
    assert!(data[0].contains('1') && data[1].contains('2') && data[2].contains('3') && data[3].contains('4'), "{data:?}");
    assert!(messages.iter().all(|m| (m.id, m.navigation) == (frame.id, frame.navigation)));
}

#[test]
fn messages_to_a_deferred_frame_that_started_by_scrolling_wait_for_its_load() {
    // Started because it scrolled near.
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &format!(
        "<div style='height:4000px'></div><iframe style='{FRAME}' src='https://child.test/far'></iframe>"));
    settle(&engine, &mut page);
    assert!(page.remote_frames().is_empty());
    engine.set_page_scroll(&mut page, 0.0, 3500.0);
    wait(&engine, &mut page, |p| p.remote_frames().len() == 1);
    check(&engine, &mut page, "frames[0].postMessage(1,'https://child.test');frames[0].postMessage(2,'https://child.test');true");
    settle(&engine, &mut page);
    assert!(engine.take_remote_messages().is_empty(), "the child has not loaded yet");
    let frame = page.remote_frames().remove(0);
    engine.remote_frame_loaded(&mut page, frame.id, frame.navigation);
    settle(&engine, &mut page);
    assert_eq!(engine.take_remote_messages().len(), 2);
    // Once loaded, messages go straight out.
    check(&engine, &mut page, "frames[0].postMessage(4,'https://child.test');true");
    settle(&engine, &mut page);
    assert_eq!(engine.take_remote_messages().len(), 1);
}

#[test]
fn plumbing_frames_that_hide_on_purpose_are_never_deferred() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &format!(
        "<div style='height:4000px'></div>\
         <iframe style='{FRAME};position:absolute;left:-9999px;top:4100px' src='https://child.test/offleft'></iframe>\
         <iframe style='{FRAME};visibility:hidden' src='https://child.test/invisible'></iframe>\
         <iframe style='{FRAME};opacity:0' src='https://child.test/transparent'></iframe>\
         <iframe style='{FRAME};position:fixed;top:3000px' src='https://child.test/fixed'></iframe>\
         <iframe style='{FRAME}' src='https://child.test/plain'></iframe>"));
    wait(&engine, &mut page, |p| p.remote_frames().len() >= 4);
    settle(&engine, &mut page);
    let mut paths: Vec<String> = page.remote_frames().iter().map(|f| f.request.url.path.clone()).collect();
    paths.sort();
    assert_eq!(paths, ["/fixed", "/invisible", "/offleft", "/transparent"]);
}

#[test]
fn a_load_handler_or_listener_added_later_starts_a_deferred_frame() {
    for add in ["document.querySelector('iframe').onload = function(){}", "document.querySelector('iframe').addEventListener('load', function(){})"] {
        let (mut engine, _) = isolated(OWNER);
        let mut page = page_with(&mut engine, &format!(
            "<div style='height:4000px'></div><iframe style='{FRAME}' src='https://child.test/far'></iframe>"));
        settle(&engine, &mut page);
        assert!(page.remote_frames().is_empty());
        engine.eval_in_page(&mut page, add);
        std::thread::sleep(Duration::from_millis(250));
        settle(&engine, &mut page);
        assert_eq!(page.remote_frames().len(), 1, "{add}");
    }
}

#[test]
fn navigating_a_deferred_frame_by_location_or_form_target_loads_the_new_target() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &format!(
        "<div style='height:4000px'></div><iframe name=f style='{FRAME}' src='https://child.test/far'></iframe>\
         <form method=get action='https://child.test/form' target=f></form>"));
    settle(&engine, &mut page);
    assert!(page.remote_frames().is_empty());
    engine.eval_in_page(&mut page, "document.forms[0].submit()");
    wait(&engine, &mut page, |p| !p.remote_frames().is_empty());
    let paths: Vec<String> = page.remote_frames().iter().map(|f| f.request.url.path.clone()).collect();
    assert_eq!(paths, ["/form"]);
    let (mut engine, _) = isolated(OWNER);
    let mut page = page_with(&mut engine, &format!(
        "<div style='height:4000px'></div><iframe style='{FRAME}' src='https://child.test/far'></iframe>"));
    settle(&engine, &mut page);
    engine.eval_in_page(&mut page, "frames[0].location.href = 'https://child.test/nav'");
    wait(&engine, &mut page, |p| !p.remote_frames().is_empty());
    let paths: Vec<String> = page.remote_frames().iter().map(|f| f.request.url.path.clone()).collect();
    assert_eq!(paths, ["/nav"]);
}

#[test]
fn an_offscreen_document_does_not_tick_css_animations_and_is_current_when_shown() {
    let mut engine = Engine::new_bundled_fonts_only();
    // next_script_due() also includes the image poller. Do not start an
    // unrelated /favicon.ico fetch whose completion would depend on DNS.
    engine.loader.load_images = false;
    let mut page = engine.load_html(
        "<style>@keyframes m{from{margin-left:0}to{margin-left:100px}} #a{width:10px;height:10px;animation:m 1s linear infinite}</style><div id=a></div>",
        url(OWNER), VIEW);
    let mut ticks = 0;
    while ticks < 40 && engine.tick(&mut page).relayout == false { ticks += 1; std::thread::sleep(Duration::from_millis(5)); }
    for _ in 0..20 { engine.tick(&mut page); std::thread::sleep(Duration::from_millis(5)); }
    assert!(page.next_script_due().is_some(), "the animation runs while shown");
    page.set_offscreen(true);
    assert!(page.next_script_due().is_none(), "nothing is due for an offscreen animation");
    for _ in 0..20 {
        assert!(!engine.tick(&mut page).relayout, "no style, layout or paint for an offscreen animation");
        std::thread::sleep(Duration::from_millis(5));
    }
    page.set_offscreen(false);
    assert!(page.next_script_due().is_some());
    std::thread::sleep(Duration::from_millis(20));
    assert!(engine.tick(&mut page).relayout, "ticking resumes at once");
    // The clock never stopped: the animation is as old as the document.
    assert_eq!(engine.eval_in_page(&mut page, "(function(){var a=document.getElementById('a').getAnimations();return String(a.length===1&&a[0].currentTime>100)})()"), "'true'");
}
