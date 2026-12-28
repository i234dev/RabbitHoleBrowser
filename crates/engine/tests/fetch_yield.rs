//! Fetch completions are delivered a time slice at a time, in the order the
//! requests were made, each followed by its own microtask checkpoint, so
//! input, rendering and timers get a turn between them. Responses are in memory.
use rabbithole_engine::net::{
    BrokeredResponse, BrokeredSocket, FetchError, NetworkBroker, RedirectCheck, Request, Response, ResponseType, Url,
};
use rabbithole_engine::{Engine, Page, Viewport};
use std::sync::Arc;
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 420., height: 260. };
const COUNT: usize = 12;

struct Broker;

impl NetworkBroker for Broker {
    fn run(&self, req: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
        let body = b"{}".to_vec();
        Ok(BrokeredResponse {
            peer: None,
            url: req.url.clone(), status: 200, reason: None,
            headers: vec![("content-type".into(), "application/json".into())],
            content_length: Some(body.len() as u64), kind: ResponseType::Basic,
            url_list: vec![req.url.clone()], opaque: false, raw_head: None, abort: None,
            body: Box::new(std::io::Cursor::new(body)),
        })
    }
    fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("unexpected local file") }
    fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> {
        panic!("unexpected socket")
    }
}

fn page() -> (Engine, Page) {
    page_with("fetch('/d' + i + '.json')")
}

/// Same page, but each continuation first reads the body (`text()`).
fn page_reading_bodies() -> (Engine, Page) {
    page_with("fetch('/d' + i + '.json').then(r => r.text())")
}

fn page_with(request: &str) -> (Engine, Page) {
    page_with_timer(request, "")
}

fn page_with_timer(request: &str, extra: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.loader.defer_scripts = false;
    engine.loader.fetcher.network_broker = Some(Arc::new(Broker));
    let html = format!(r#"<!doctype html><body><script>
        window.log = [];
        {extra}
        document.body.addEventListener('ping', () => {{ window.pingAt = window.log.length; }});
        for (let i = 0; i < {COUNT}; i++) {{
            {request}.then(() => {{
                const t = Date.now(); while (Date.now() - t < 30) {{}}
                window.log.push('c' + i);
                Promise.resolve().then(() => window.log.push('m' + i));
            }});
        }}
    </script>"#);
    let page = engine.load_html(&html, Url::parse_absolute("https://example.test/page").unwrap(), VIEW);
    (engine, page)
}

fn done(engine: &Engine, page: &mut Page) -> usize {
    engine.eval_in_page(page, "window.log.length").parse().unwrap()
}

fn run_to_end(engine: &Engine, page: &mut Page) {
    let until = Instant::now() + Duration::from_secs(10);
    while done(engine, page) < 2 * COUNT {
        assert!(Instant::now() < until, "fetches did not all complete");
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn many_ready_fetches_do_not_complete_in_one_tick() {
    let (engine, mut page) = page();
    std::thread::sleep(Duration::from_millis(400));
    let _ = engine.tick(&mut page);
    let first = done(&engine, &mut page);
    assert!(first >= 2, "the first tick delivers at least one completion");
    assert!(first < 2 * COUNT, "one tick delivered all {COUNT} completions (360 ms of callbacks)");
    run_to_end(&engine, &mut page);
}

#[test]
fn completions_keep_their_order_and_microtask_timing() {
    let (engine, mut page) = page();
    std::thread::sleep(Duration::from_millis(400));
    run_to_end(&engine, &mut page);
    let expected: Vec<String> = (0..COUNT).flat_map(|i| [format!("c{i}"), format!("m{i}")]).collect();
    assert_eq!(engine.eval_in_page(&mut page, "log.join(',')"), format!("'{}'", expected.join(",")));
}

#[test]
fn an_event_between_ticks_runs_before_the_remaining_completions() {
    let (engine, mut page) = page();
    std::thread::sleep(Duration::from_millis(400));
    let _ = engine.tick(&mut page);
    let before = done(&engine, &mut page);
    assert!(before < 2 * COUNT);
    engine.eval_in_page(&mut page, "document.body.dispatchEvent(new Event('ping')); 0");
    run_to_end(&engine, &mut page);
    assert_eq!(engine.eval_in_page(&mut page, "pingAt"), before.to_string());
}

/// The first tick delivers the completions and starts the body reads; after
/// a pause every read has its bytes.
fn reads_ready(engine: &Engine, page: &mut Page) {
    let _ = engine.tick(page);
    std::thread::sleep(Duration::from_millis(400));
}

/// Tick until one tick delivers something (the page may defer a tick after a
/// long one).
fn tick_that_delivers(engine: &Engine, page: &mut Page) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < until, "no tick delivered anything");
        let delivered = done(engine, page);
        let _ = engine.tick(page);
        if done(engine, page) > delivered {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn many_ready_body_reads_do_not_complete_in_one_tick() {
    let (engine, mut page) = page_reading_bodies();
    std::thread::sleep(Duration::from_millis(400));
    reads_ready(&engine, &mut page);
    let delivered_before = done(&engine, &mut page);
    tick_that_delivers(&engine, &mut page);
    let delivered = done(&engine, &mut page);
    assert!(delivered > delivered_before);
    assert!(delivered < 2 * COUNT, "one tick delivered all {COUNT} body continuations (360 ms of callbacks)");
    run_to_end(&engine, &mut page);
}

#[test]
fn body_read_continuations_each_get_their_own_microtask_checkpoint() {
    // Body reads finish in the order their bytes arrive, which is not fixed
    // (reads run on other threads): what is fixed is that each continuation
    // is followed at once by its own microtask, and none is lost or repeated.
    let (engine, mut page) = page_reading_bodies();
    std::thread::sleep(Duration::from_millis(400));
    run_to_end(&engine, &mut page);
    let log = engine.eval_in_page(&mut page, "log.join(',')");
    let entries: Vec<&str> = log.trim_matches('\'').split(',').collect();
    let mut seen = vec![false; COUNT];
    for pair in entries.chunks(2) {
        let i: usize = pair[0].strip_prefix('c').expect("a continuation").parse().unwrap();
        assert_eq!(pair[1], format!("m{i}"), "the microtask did not follow its continuation: {log}");
        assert!(!std::mem::replace(&mut seen[i], true), "continuation {i} ran twice");
    }
    assert!(seen.iter().all(|s| *s), "a continuation is missing: {log}");
}

/// A due timer still gets a turn while a backlog of completions (or body
/// reads) is delivered: some run of the 5 ms interval saw only part of the
/// continuations done, instead of all of them waiting for the backlog to end.
const TIMER: &str = "window.timerAt = []; setInterval(() => { window.timerAt.push(window.log.length); }, 5);";

fn timer_ran_mid_burst(engine: &Engine, page: &mut Page) -> bool {
    let at = engine.eval_in_page(page, "timerAt.join(',')");
    at.trim_matches('\'').split(',').filter_map(|n| n.parse::<usize>().ok()).any(|n| n > 0 && n < 2 * COUNT)
}

#[test]
fn a_due_timer_runs_during_a_burst_of_completions() {
    let (engine, mut page) = page_with_timer("fetch('/d' + i + '.json')", TIMER);
    std::thread::sleep(Duration::from_millis(400));
    run_to_end(&engine, &mut page);
    assert!(timer_ran_mid_burst(&engine, &mut page), "the due timer waited for all {COUNT} completions");
}

/// Weak on the base (it passes about 1 run in 10 there: a read tick can leave
/// the timer a turn by chance); the slice-split tests and the completions
/// burst test above carry the fail-on-base proof.
#[test]
fn a_due_timer_runs_during_a_burst_of_body_reads() {
    let (engine, mut page) = page_with_timer("fetch('/d' + i + '.json').then(r => r.text())", TIMER);
    std::thread::sleep(Duration::from_millis(400));
    run_to_end(&engine, &mut page);
    assert!(timer_ran_mid_burst(&engine, &mut page), "the due timer waited for all {COUNT} body continuations");
}
