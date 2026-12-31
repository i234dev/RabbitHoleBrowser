//! How a scroll by the user ends: it settles on a snap position and fires
//! one `scrollend`.
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(body: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        &format!("<!doctype html><style>html,body{{margin:0;padding:0}}</style>{body}"),
        Url::parse("https://example.test/user").unwrap(),
        Viewport { width: 800., height: 600. },
    );
    eval(&engine, &mut page, r#"
        window.log = [];
        for (const t of [document, document.getElementById('port')])
            for (const e of ['scrollend', 'scrollsnapchange'])
                if (t) t.addEventListener(e, (v) => { if (v.target === t) log.push((t === document ? 'page' : 'port') + ':' + e); });
        0"#);
    (engine, page)
}

fn eval(engine: &Engine, page: &mut Page, script: &str) -> String {
    engine.eval_in_page(page, script).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Tick the page for `ms`, as an embedder does.
fn run(engine: &Engine, page: &mut Page, ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        engine.tick(page);
        engine.update_rendering(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Tick until something was logged and the page is quiet again.
fn settle(engine: &Engine, page: &mut Page) -> String {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end && eval(engine, page, "String(log.some(l => l.endsWith('scrollend')))") != "true" {
        run(engine, page, 20);
    }
    run(engine, page, 300);
    eval(engine, page, "log.join()")
}

/// The engine's: a scroll by steps ends when the scroller was still this long.
const QUIET: Duration = Duration::from_millis(100);

/// A glide here takes 120 ms or more: a page ticked more often than this shows a step of it.
const HALF_GLIDE: Duration = Duration::from_millis(60);

/// `settle` for a scroll begun after `since`, and the longest the page then
/// went without a tick until the end.
fn settle_timed(engine: &Engine, page: &mut Page, since: Instant) -> (String, Duration) {
    let (mut last, mut gap) = (since, Duration::ZERO);
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end && eval(engine, page, "String(log.some(l => l.endsWith('scrollend')))") != "true" {
        engine.tick(page);
        engine.update_rendering(page);
        std::thread::sleep(Duration::from_millis(5));
        gap = gap.max(last.elapsed());
        last = Instant::now();
    }
    (settle(engine, page), gap)
}

const PLAIN: &str = "<div id=port style='width:200px;height:200px;overflow:auto'><div style='height:2000px'></div></div><div style='height:3000px'></div>";

const SLIDES: &str = r#"<div id=port style="width:300px;height:100px;overflow:auto;display:flex;scroll-snap-type:x mandatory">
    <div style="flex:none;width:300px;scroll-snap-align:start"></div><div style="flex:none;width:300px;scroll-snap-align:start"></div>
    <div style="flex:none;width:300px;scroll-snap-align:start"></div></div>"#;

#[test]
fn several_steps_end_in_one_scrollend() {
    // (A machine that stalls between a step and its tick ends the scroll there: once more.)
    let (e, mut page) = (0..5)
        .find_map(|_| {
            let (e, mut page) = load(PLAIN);
            let mut stalled = false;
            for _ in 0..4 {
                let step = Instant::now();
                assert!(e.scroll_at(&mut page, 20., 20., 0., 25.));
                e.tick(&mut page);
                stalled |= step.elapsed() >= QUIET;
            }
            (!stalled).then_some((e, page))
        })
        .expect("a run of steps without a stall");
    assert_eq!(eval(&e, &mut page, "log.join()"), "");
    assert_eq!(settle(&e, &mut page), "port:scrollend");
    assert_eq!(eval(&e, &mut page, "port.scrollTop"), "100");
    // The page the same way; a step that moves nothing is not a scroll.
    eval(&e, &mut page, "log = []; 0");
    e.user_scroll_page(&mut page, 0., 0.);
    assert!(!e.scroll_at(&mut page, 20., 20., -30., 0.));
    run(&e, &mut page, 300);
    assert_eq!(eval(&e, &mut page, "log.join()"), "");
    e.user_scroll_page(&mut page, 0., 40.);
    e.user_scroll_page(&mut page, 0., 80.);
    assert_eq!(settle(&e, &mut page), "page:scrollend");
}

#[test]
fn nothing_settles_while_the_finger_is_down() {
    let (e, mut page) = load(SLIDES);
    e.hold_user_scroll(&mut page, true);
    assert!(e.scroll_at(&mut page, 20., 20., 200., 0.));
    e.tick(&mut page);
    run(&e, &mut page, 400);
    assert_eq!(eval(&e, &mut page, "log.join() + port.scrollLeft"), "200");
    e.hold_user_scroll(&mut page, false);
    assert_eq!(settle(&e, &mut page), "port:scrollsnapchange,port:scrollend");
    assert_eq!(eval(&e, &mut page, "port.scrollLeft"), "300");
}

#[test]
fn a_short_scroll_goes_back_and_does_not_jump_on_the_way() {
    // (A machine that stalls for the whole glide shows no step: once more.)
    for _ in 0..5 {
        let (e, mut page) = load(SLIDES);
        eval(&e, &mut page, "window.seen = []; port.addEventListener('scroll', () => seen.push(port.scrollLeft)); 0");
        let since = Instant::now();
        assert!(e.scroll_at(&mut page, 20., 20., 100., 0.));
        let (log, gap) = settle_timed(&e, &mut page, since);
        assert_eq!(log, "port:scrollend");
        assert_eq!(eval(&e, &mut page, "port.scrollLeft"), "0");
        // It glides: some step lies between where the user left it and the end.
        if eval(&e, &mut page, "String(seen.some(x => x > 0 && x < 100))") == "true" {
            return;
        }
        assert!(gap >= HALF_GLIDE, "no step between the ends: {}", eval(&e, &mut page, "seen.join()"));
    }
    panic!("the machine stalled in every run");
}

#[test]
fn a_long_scroll_does_not_pass_an_area_that_always_stops() {
    let (e, mut page) = load(&SLIDES.replace("scroll-snap-align:start", "scroll-snap-align:start;scroll-snap-stop:always"));
    assert!(e.scroll_at(&mut page, 20., 20., 580., 0.));
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "port.scrollLeft"), "300");
}

#[test]
fn a_script_scroll_replaces_the_users() {
    let (e, mut page) = load(PLAIN);
    assert!(e.scroll_at(&mut page, 20., 20., 0., 25.));
    eval(&e, &mut page, "port.scrollTop = 500; 0");
    assert_eq!(settle(&e, &mut page), "port:scrollend");
    assert_eq!(eval(&e, &mut page, "port.scrollTop"), "500");
}

#[test]
fn a_smooth_script_scroll_glides_to_its_snap_position() {
    // (A machine that stalls for the whole glide shows no step: once more.)
    for _ in 0..5 {
        let (e, mut page) = load(SLIDES);
        let since = Instant::now();
        eval(&e, &mut page, "window.seen = []; port.addEventListener('scroll', () => seen.push(port.scrollLeft)); port.scrollTo({ left: 280, behavior: 'smooth' }); 0");
        let (_, gap) = settle_timed(&e, &mut page, since);
        assert_eq!(eval(&e, &mut page, "port.scrollLeft"), "300");
        if eval(&e, &mut page, "String(seen.some(x => x > 0 && x < 300))") == "true" {
            return;
        }
        assert!(gap >= HALF_GLIDE, "no step between the ends: {}", eval(&e, &mut page, "seen.join()"));
    }
    panic!("the machine stalled in every run");
}

#[test]
fn a_layout_change_does_not_pull_a_scroll_from_under_the_finger() {
    let (e, mut page) = load(SLIDES);
    e.hold_user_scroll(&mut page, true);
    assert!(e.scroll_at(&mut page, 20., 20., 200., 0.));
    run(&e, &mut page, 50);
    eval(&e, &mut page, "document.querySelectorAll('#port > div').forEach(d => d.style.width = '290px'); 0");
    run(&e, &mut page, 200);
    assert_eq!(eval(&e, &mut page, "String(port.scrollLeft)"), "200");
    e.hold_user_scroll(&mut page, false);
    assert_eq!(settle(&e, &mut page), "port:scrollsnapchange,port:scrollend");
    assert_eq!(eval(&e, &mut page, "String(port.scrollLeft)"), "290");
}

/// A flick over a snapping scroller goes on in its direction, however weak it
/// is, and as far as its speed carries it.
#[test]
fn a_flick_lands_on_a_snap_position_ahead() {
    let strip = |stop: &str| {
        let slide = format!("<div style='flex:none;width:300px;scroll-snap-align:start{stop}'></div>");
        format!("<div id=port style='width:300px;height:100px;overflow:auto;display:flex;scroll-snap-type:x mandatory'>{}</div>", slide.repeat(6))
    };
    let flick = |stop: &str, drag: f32, more: f32| {
        let (e, mut page) = load(&strip(stop));
        e.hold_user_scroll(&mut page, true);
        assert!(e.scroll_at(&mut page, 20., 20., drag, 0.));
        assert!(e.fling_user_scroll(&mut page, more, 0.), "{stop} {drag} {more}");
        e.hold_user_scroll(&mut page, false);
        assert_eq!(settle(&e, &mut page).matches("port:scrollend").count(), 1);
        eval(&e, &mut page, "port.scrollLeft")
    };
    // Weak ones: the nearest position is behind.
    assert_eq!(flick("", 40., 30.), "300");
    assert_eq!(flick("", 80., 700.), "900");
    assert_eq!(flick("", 80., 9000.), "1500", "the end");
    assert_eq!(flick("", 200., -90.), "0", "back");
    for more in [30., 700., 9000.] {
        assert_eq!(flick(";scroll-snap-stop:always", 80., more), "300");
    }
}

#[test]
fn a_flick_leaves_a_scroller_that_does_not_snap_to_the_embedder() {
    let (e, mut page) = load(PLAIN);
    e.hold_user_scroll(&mut page, true);
    assert!(e.scroll_at(&mut page, 20., 20., 0., 25.));
    assert!(!e.fling_user_scroll(&mut page, 0., 400.));
    assert_eq!(eval(&e, &mut page, "port.scrollTop"), "25");
}

/// Slides with a snap position every pixel: wherever a glide is, it is on one.
fn pixel_strip() -> String {
    format!("<div id=port style='width:300px;height:100px;overflow:auto;display:flex;scroll-snap-type:x mandatory'>{}<div style='flex:none;width:300px'></div></div>",
        "<div style='flex:none;width:1px;height:9px;scroll-snap-align:start'></div>".repeat(900))
}

const STRIP: &str = r#"<div id=port style="width:300px;height:100px;overflow:auto;display:flex;scroll-snap-type:x mandatory">
    <div style="flex:none;width:300px;scroll-snap-align:start"></div><div style="flex:none;width:300px;scroll-snap-align:start"></div>
    <div style="flex:none;width:300px;scroll-snap-align:start"></div><div style="flex:none;width:300px;scroll-snap-align:start"></div>
    <div style="flex:none;width:300px;scroll-snap-align:start"></div><div style="flex:none;width:300px;scroll-snap-align:start"></div></div>"#;

fn drag(engine: &Engine, page: &mut Page, by: f32) -> bool {
    engine.hold_user_scroll(page, true);
    engine.scroll_at(page, 20., 20., by, 0.)
}

/// Every `scrollend` until long after the last glide, and where the scroller is.
fn ends(engine: &Engine, page: &mut Page) -> (usize, String) {
    settle(engine, page);
    run(engine, page, 600);
    let log = eval(engine, page, "log.join()");
    (log.matches("port:scrollend").count(), eval(engine, page, "port.scrollLeft"))
}

#[test]
fn a_flick_does_not_end_at_a_snap_position_on_its_way() {
    let (e, mut page) = load(&pixel_strip());
    assert!(drag(&e, &mut page, 80.));
    assert!(e.fling_user_scroll(&mut page, 700.5, 0.));
    e.hold_user_scroll(&mut page, false);
    let (n, at) = ends(&e, &mut page);
    assert_eq!(n, 1);
    assert!(["780", "781"].contains(&at.as_str()), "{at}");
}

/// An embedder can hold the scroll until its own flick would have stopped.
#[test]
fn a_flick_ends_once_when_it_is_let_go_after_its_glide() {
    let (e, mut page) = load(STRIP);
    assert!(drag(&e, &mut page, 80.));
    assert!(e.fling_user_scroll(&mut page, 700., 0.));
    assert_eq!(settle(&e, &mut page).matches("port:scrollend").count(), 1);
    e.hold_user_scroll(&mut page, false);
    assert_eq!(ends(&e, &mut page), (1, "900".into()));
}

#[test]
fn a_finger_that_takes_over_a_glide_ends_it_once() {
    let (e, mut page) = load(STRIP);
    assert!(drag(&e, &mut page, 80.));
    assert!(e.fling_user_scroll(&mut page, 9000., 0.));
    e.hold_user_scroll(&mut page, false);
    e.tick(&mut page);
    // Down again before anything else, then back towards the start.
    let at: f32 = eval(&e, &mut page, "port.scrollLeft").parse().unwrap();
    assert!(drag(&e, &mut page, 40. - at));
    run(&e, &mut page, 700);
    assert_eq!(eval(&e, &mut page, "log.filter(l => l.endsWith('scrollend')).join() + port.scrollLeft"), "40", "the glide is over and the finger holds it");
    e.hold_user_scroll(&mut page, false);
    assert_eq!(ends(&e, &mut page), (1, "0".into()));
}

#[test]
fn a_finger_that_only_touches_leaves_the_glide_its_end() {
    let (e, mut page) = load(STRIP);
    assert!(drag(&e, &mut page, 80.));
    assert!(e.fling_user_scroll(&mut page, 700., 0.));
    e.hold_user_scroll(&mut page, false);
    e.tick(&mut page);
    e.hold_user_scroll(&mut page, true);
    run(&e, &mut page, 50);
    e.hold_user_scroll(&mut page, false);
    assert_eq!(ends(&e, &mut page), (1, "900".into()));
}

/// The embedder keeps the steps of a flick that needs no help to land on a snap position.
#[test]
fn a_flick_that_ends_on_a_snap_position_ends_once() {
    let (e, mut page) = load(STRIP);
    assert!(drag(&e, &mut page, 80.));
    assert!(!e.fling_user_scroll(&mut page, 220., 0.));
    for _ in 0..4 {
        assert!(e.scroll_at(&mut page, 20., 20., 55., 0.));
        e.tick(&mut page);
    }
    e.hold_user_scroll(&mut page, false);
    assert_eq!(ends(&e, &mut page), (1, "300".into()));
}

#[test]
fn a_flick_at_the_edge_ends_once() {
    let (e, mut page) = load(STRIP);
    // Towards the start, at the start: nothing moves and nothing ends.
    assert!(!drag(&e, &mut page, -40.));
    assert!(!e.fling_user_scroll(&mut page, -500., 0.));
    e.hold_user_scroll(&mut page, false);
    run(&e, &mut page, 300);
    assert_eq!(eval(&e, &mut page, "log.join() + port.scrollLeft"), "0");
    // Against the end, from close to it.
    eval(&e, &mut page, "port.scrollLeft = 1500; 0");
    settle(&e, &mut page);
    eval(&e, &mut page, "log = []; 0");
    assert!(drag(&e, &mut page, -30.));
    assert!(e.fling_user_scroll(&mut page, 5000., 0.));
    e.hold_user_scroll(&mut page, false);
    assert_eq!(ends(&e, &mut page), (1, "1500".into()));
}

#[test]
fn a_slow_drag_without_a_flick_ends_once() {
    for (by, to) in [(200., "300"), (100., "0"), (430., "300"), (300., "300")] {
        let (e, mut page) = load(STRIP);
        for _ in 0..4 {
            assert!(drag(&e, &mut page, by / 4.));
            e.tick(&mut page);
        }
        run(&e, &mut page, 150);
        assert_eq!(eval(&e, &mut page, "log.filter(l => l.endsWith('scrollend')).join()"), "", "{by}");
        e.hold_user_scroll(&mut page, false);
        assert_eq!(ends(&e, &mut page), (1, to.into()), "{by}");
    }
}

#[test]
fn a_flick_inside_a_frame_ends_once() {
    for (strip, more, to) in [(STRIP.to_string(), 700., ["900", "900"]), (pixel_strip(), 700.5, ["780", "781"])] {
        let doc = format!("<!doctype html><style>body{{margin:0}}</style>{strip}").replace('"', "'");
        let (e, mut page) = load(&format!("<iframe id=f width=400 height=200 style='border:0' srcdoc=\"{doc}\"></iframe>"));
        for _ in 0..50 {
            run(&e, &mut page, 20);
            if eval(&e, &mut page, "String(!!f.contentDocument.getElementById('port'))") == "true" {
                break;
            }
        }
        eval(&e, &mut page, "window.port = f.contentDocument.getElementById('port'); port.addEventListener('scrollend', () => log.push('port:scrollend')); 0");
        assert!(drag(&e, &mut page, 80.));
        assert!(e.fling_user_scroll(&mut page, more, 0.));
        e.hold_user_scroll(&mut page, false);
        let (n, at) = ends(&e, &mut page);
        assert_eq!(n, 1);
        assert!(to.contains(&at.as_str()), "{at}");
    }
}
