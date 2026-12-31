//! What a wheel or a finger moves: what is painted topmost under it, along
//! its containing blocks.

use rabbithole_engine::net::Url;
use rabbithole_engine::ScrollInput::{self, Touch, Wheel};
use rabbithole_engine::ScrollStep::{self, Free, Kept, Moved};
use rabbithole_engine::{Engine, Modifiers, Page, TouchPhase, Viewport};

fn load(body: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let html = format!("<!doctype html><style>
        body {{ margin: 0 }} .port {{ width: 200px; height: 100px; overflow: auto }} .tall {{ height: 1000px }}
        </style>{body}");
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 600. });
    engine.tick(&mut page);
    engine.update_rendering(&mut page);
    (engine, page)
}

fn eval(engine: &Engine, page: &mut Page, script: &str) -> String {
    engine.eval_in_page(page, script).trim_matches('\'').to_string()
}

/// A step down at a point, a scroll of its own.
fn step(engine: &Engine, page: &mut Page, at: (f32, f32), input: ScrollInput) -> ScrollStep {
    engine.hold_user_scroll(page, false);
    engine.user_scroll_step(page, at, 0., 30., input)
}

/// The id of what a step at a point moves, by wheel and by finger.
#[track_caller]
fn moves(engine: &Engine, page: &mut Page, at: (f32, f32), id: &str) {
    let node = page.doc.element_by_id(id).expect("the scroller");
    for input in [Wheel, Touch] {
        assert_eq!(step(engine, page, at, input), Moved(Some(node)), "{input:?} at {at:?} is for {id}");
    }
}

/// A header with its menu open over content that comes later.
fn menu(header: &str, menu: &str, main: &str) -> String {
    format!("<header style='height:40px;{header}'><div style='position:absolute;top:40px;left:0;{menu}'>
        <div class=port id=menu><div class=tall></div></div></div></header><main style='{main}'><div class=tall></div></main>")
}

#[test]
fn a_menu_over_later_content_scrolls() {
    for (header, inner, main) in [
        ("position:relative;z-index:50", "", ""),
        ("position:relative;z-index:50", "z-index:2", "position:relative"),
        ("position:relative;z-index:50", "", "position:relative;z-index:9"),
        ("position:sticky;top:0;z-index:50", "", "position:relative"),
        ("position:relative", "z-index:1", "transform:translate(0)"),
        ("position:fixed;top:0;left:0;z-index:1", "", "position:relative;opacity:.9"),
    ] {
        let (e, mut page) = load(&menu(header, inner, main));
        moves(&e, &mut page, (50., 90.), "menu");
        assert_eq!(step(&e, &mut page, (50., 300.), Wheel), Free, "below the menu: {header}/{main}");
    }
}

#[test]
fn a_menu_under_the_content_does_not() {
    for (header, inner) in [("position:relative;z-index:1", ""), ("", "z-index:-1"), ("position:relative;z-index:1", "z-index:99")] {
        let (e, mut page) = load(&menu(header, inner, "position:relative;z-index:2"));
        assert_eq!(step(&e, &mut page, (50., 90.), Wheel), Free, "{header}/{inner}");
    }
}

#[test]
fn a_layer_that_lets_the_pointer_through_does_not_stop_it() {
    let cover = |style: &str| format!("<div class=port id=under><div class=tall></div></div><div class=port id=over style='position:absolute;top:0;left:0;z-index:9;{style}'><div class=tall></div></div>");
    for (style, id) in [("", "over"), ("pointer-events:none", "under"), ("visibility:hidden", "under")] {
        let (e, mut page) = load(&cover(style));
        moves(&e, &mut page, (50., 50.), id);
    }
}

#[test]
fn the_scroll_goes_on_along_the_containing_blocks() {
    let page_of = |port: &str, badge: &str| format!("<div style='position:relative'><div class=port id=port style='{port}'>
        <div class=tall><div id=badge style='top:0;left:0;width:50px;height:50px;{badge}'></div></div></div></div>");
    // The badge does not move with the list it is written in.
    for (port, badge, inside) in [
        ("", "position:absolute", false),
        ("", "position:fixed", false),
        ("position:relative", "position:absolute", true),
        ("position:relative", "position:fixed", false),
        ("transform:translate(0)", "position:fixed", true),
        ("", "position:relative", true),
    ] {
        let (e, mut page) = load(&page_of(port, badge));
        let badge_node = page.doc.element_by_id("badge");
        assert_eq!(page.node_at_viewport(25., 25.), badge_node);
        if inside {
            moves(&e, &mut page, (25., 25.), "port");
        } else {
            assert_eq!(step(&e, &mut page, (25., 25.), Wheel), Free, "{port}/{badge}");
        }
        moves(&e, &mut page, (150., 50.), "port");
    }
}

#[test]
fn a_scroller_at_its_end_hands_the_step_to_the_one_around_it() {
    let (e, mut page) = load("<div class=port id=outer><div class=port id=inner style='width:100px;height:50px'><div style='height:70px'></div></div><div class=tall></div></div>");
    let (inner, outer) = (page.doc.element_by_id("inner"), page.doc.element_by_id("outer"));
    for want in [inner, outer, outer] {
        assert_eq!(e.user_scroll_step(&mut page, (20., 20.), 0., 20., Touch), Moved(want));
    }
    eval(&e, &mut page, "outer.scrollTop = 0; inner.style.overscrollBehavior = 'contain'");
    assert_eq!(step(&e, &mut page, (20., 20.), Wheel), Kept);
    assert_eq!(e.user_scroll_step(&mut page, (150., 20.), 0., 5000., Wheel), Moved(outer));
    assert_eq!(e.user_scroll_step(&mut page, (150., 20.), 0., 5., Wheel), Free);
}

#[test]
fn a_menu_scrolls_while_the_page_is_locked() {
    let (e, mut page) = load(&menu("position:relative;z-index:50", "", ""));
    eval(&e, &mut page, "document.body.style.overflow = 'hidden'");
    moves(&e, &mut page, (50., 90.), "menu");
    assert_eq!(e.viewport_scroll_lock(&page), (true, true));
}

#[test]
fn a_modal_dialog_takes_the_scroll_and_what_is_behind_does_not() {
    let (e, mut page) = load("<div class=port id=behind style='width:400px;height:600px'><div class=tall></div></div>
        <dialog id=d style='margin:0;padding:0;border:0;top:50px;left:50px'><div class=port id=inside><div class=tall></div></div></dialog>");
    moves(&e, &mut page, (100., 100.), "behind");
    eval(&e, &mut page, "d.showModal()");
    e.update_rendering(&mut page);
    moves(&e, &mut page, (100., 100.), "inside");
    assert_eq!(step(&e, &mut page, (300., 400.), Wheel), Free);
}

#[test]
fn a_frame_scrolls_where_it_is_on_top_and_then_what_is_around_it() {
    let frame = "<iframe id=f style='display:block;border:0;width:200px;height:100px' srcdoc=\"<style>body{margin:0}</style><div id=in style='width:100px;height:100px;overflow:auto'><div style='height:140px'></div></div><div style='height:30px'></div>\"></iframe>";
    let (e, mut page) = load(&format!("<div class=port id=outer>{frame}<div class=tall></div></div><div id=cover style='position:absolute;top:0;left:120px;width:80px;height:100px'></div>"));
    let outer = page.doc.element_by_id("outer");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while eval(&e, &mut page, "String(!!f.contentDocument?.getElementById('in'))") != "true" {
        assert!(std::time::Instant::now() < until, "the document of the frame");
        std::thread::sleep(std::time::Duration::from_millis(5));
        e.tick(&mut page);
    }
    e.update_rendering(&mut page);
    let offsets = |page: &mut Page| eval(&e, page, "[f.contentDocument.getElementById('in').scrollTop, f.contentWindow.scrollY, outer.scrollTop].join()");
    for (want, at) in [(Moved(None), "40,0,0"), (Moved(None), "40,30,0"), (Moved(outer), "40,30,40")] {
        assert_eq!(e.user_scroll_step(&mut page, (20., 20.), 0., 40., Touch), want);
        assert_eq!(offsets(&mut page), at);
    }
    eval(&e, &mut page, "outer.scrollTop = 0; f.contentWindow.scrollTo(0, 0)");
    assert_eq!(step(&e, &mut page, (150., 50.), Wheel), Free, "covered");
}

#[test]
fn shadow_trees_are_crossed() {
    // Out of a shadow tree, and into one through its slot.
    let (e, mut page) = load("<div class=port id=scroller><div><template shadowrootmode=open><div style='height:900px'></div></template></div></div>
        <div style='position:relative;z-index:1'><div id=host><p id=light style='margin:0;height:900px'></p><template shadowrootmode=open>
        <div id=inner style='height:100px;overflow:auto'><slot></slot></div></template></div></div>");
    moves(&e, &mut page, (50., 50.), "scroller");
    let light = page.doc.element_by_id("light");
    assert_eq!(page.node_at_viewport(50., 150.), light);
    assert!(matches!(step(&e, &mut page, (50., 150.), Wheel), Moved(Some(_))));
    assert_eq!(eval(&e, &mut page, "host.shadowRoot.getElementById('inner').scrollTop"), "30");
}

#[test]
fn a_scroller_is_where_its_transform_puts_it() {
    let (e, mut page) = load("<div class=port id=under><div class=tall></div></div>
        <div class=port id=drawer style='position:absolute;top:0;left:-200px;will-change:transform'><div class=tall></div></div>");
    moves(&e, &mut page, (50., 50.), "under");
    eval(&e, &mut page, "drawer.style.transform = 'translateX(200px)'");
    e.update_rendering(&mut page);
    moves(&e, &mut page, (50., 50.), "drawer");
}

#[test]
fn one_scroll_keeps_what_it_started_on() {
    let (e, mut page) = load("<div class=port id=a><div class=tall></div></div><div class=port id=b style='position:absolute;top:0;left:0;display:none'><div class=tall></div></div>");
    let (a, b) = (page.doc.element_by_id("a"), page.doc.element_by_id("b"));
    let at = (50., 50.);
    for input in [Wheel, Touch] {
        eval(&e, &mut page, "b.style.display = 'none'");
        assert_eq!(step(&e, &mut page, at, input), Moved(a));
        eval(&e, &mut page, "b.style.display = 'block'");
        assert_eq!(e.user_scroll_step(&mut page, at, 0., 5., input), Moved(a), "{input:?} goes on");
        assert_eq!(e.user_scroll_step(&mut page, (51., 50.), 0., 5., input), Moved(b), "{input:?} elsewhere");
    }
    // The next finger is another scroll, and so is a wheel after a rest.
    eval(&e, &mut page, "b.style.display = 'none'");
    assert_eq!(step(&e, &mut page, at, Touch), Moved(a));
    eval(&e, &mut page, "b.style.display = 'block'");
    e.touch(&mut page, TouchPhase::Start, 1, 50., 50., Modifiers::default(), true);
    assert_eq!(e.user_scroll_step(&mut page, at, 0., 5., Touch), Moved(b));
    eval(&e, &mut page, "b.style.display = 'none'");
    assert_eq!(step(&e, &mut page, at, Wheel), Moved(a));
    eval(&e, &mut page, "b.style.display = 'block'");
    std::thread::sleep(std::time::Duration::from_millis(550));
    assert_eq!(e.user_scroll_step(&mut page, at, 0., 5., Wheel), Moved(b));
    // What it started on is gone.
    eval(&e, &mut page, "b.remove()");
    assert_eq!(e.user_scroll_step(&mut page, at, 0., 5., Wheel), Moved(a));
}

#[test]
fn a_pull_asks_what_is_on_top() {
    let (e, mut page) = load(&menu("position:relative;z-index:50", "", ""));
    assert!(e.pull_reaches_page(&page, (50., 90.)));
    eval(&e, &mut page, "menu.scrollTop = 40");
    assert!(!e.pull_reaches_page(&page, (50., 90.)), "the menu has something above");
    assert!(e.pull_reaches_page(&page, (50., 300.)));
    eval(&e, &mut page, "menu.scrollTop = 0; menu.style.overscrollBehavior = 'contain'");
    e.update_rendering(&mut page);
    assert!(!e.pull_reaches_page(&page, (50., 90.)));
}

#[test]
fn the_browser_is_told_where_scrollers_can_be() {
    let (_, page) = load("<style>.port{width:100px;height:50px}</style>
        <div style='width:300px;height:20px;overflow:hidden'><div style='position:absolute;top:40px'><div class=port></div><div class=port><div class=tall></div></div></div></div>
        <div style='position:absolute;top:200px;left:-100px;transform:translateX(120px)'><div class=port><div class=tall></div></div></div>
        <div style='position:absolute;top:300px;left:0;height:400px'><div style='position:sticky;top:10px'><div class=port><div class=tall></div></div></div></div>");
    let mut seen = vec![];
    page.layout.root.visit_user_scroll_containers(|_, _, r| { seen.push((r.x, r.y, r.w, r.h)); true });
    assert_eq!(seen, [
        (0., 90., 100., 50.),   // Its containing block is outside the box that clips.
        (20., 200., 100., 50.), // Where the transform puts it.
        (0., 300., 100., 400.), // All the way it can stick.
    ]);
}

/// What a scroll by the user fires in the document of a frame, on its scrollers and on its viewport:
/// `scroll` at the next tick, once for all the steps before it, and `scrollend` once when it is over.
#[test]
fn a_scroll_inside_a_frame_fires_its_events_there() {
    let log = "<script>const log = [];
        for (const t of ['scroll', 'scrollend']) document.addEventListener(t, e => log.push((e.target.id || 'doc') + ' ' + t + ' ' + (e.target.id ? e.target.scrollTop : scrollY)), true);</script>";
    let inner = format!("<!doctype html><body style='margin:0'><div id=a style='width:200px;height:100px;overflow:auto'><div style='height:1000px'></div></div><div style='height:2000px'></div>{log}");
    let (e, mut page) = load("<iframe id=f style='width:300px;height:300px;border:0;display:block'></iframe>");
    let wait = |page: &mut Page, ms: u64| {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            e.tick(page);
            e.update_rendering(page);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    for (nested, (x, y)) in [(false, (0., 0.)), (true, (0., 50.))] {
        let html = if nested { format!("<!doctype html><body style='margin:0'><div style='height:50px'></div><iframe style='width:300px;height:250px;border:0;display:block' srcdoc=\"{}\"></iframe>", inner.replace('"', "&quot;")) } else { inner.clone() };
        let doc = if nested { "f.contentDocument.querySelector('iframe').contentWindow" } else { "f.contentWindow" };
        eval(&e, &mut page, &format!("f.srcdoc = {html:?}; 0"));
        let ready = format!("{{ let w; try {{ w = {doc} }} catch (e) {{}} String(!!(w && w.eval && w.eval('typeof log') === 'object')) }}");
        for _ in 0..200 {
            if eval(&e, &mut page, &ready) == "true" { break; }
            wait(&mut page, 10);
        }
        wait(&mut page, 50);
        let read = format!("{doc}.eval('log.splice(0).join()')");
        eval(&e, &mut page, &read);
        for (at, name) in [((50. + x, 50. + y), "a"), ((50. + x, 150. + y), "doc")] {
            e.hold_user_scroll(&mut page, true);
            assert_eq!(e.user_scroll_step(&mut page, at, 0., 30., Touch), Moved(None), "{name}");
            assert_eq!(e.user_scroll_step(&mut page, at, 0., 30., Touch), Moved(None), "{name}");
            wait(&mut page, 30);
            assert_eq!(eval(&e, &mut page, &read), format!("{name} scroll 60"), "nested: {nested}");
            assert_eq!(e.user_scroll_step(&mut page, at, 0., 30., Touch), Moved(None), "{name}");
            wait(&mut page, 30);
            assert_eq!(eval(&e, &mut page, &read), format!("{name} scroll 90"), "nested: {nested}");
            e.hold_user_scroll(&mut page, false);
            wait(&mut page, 400);
            assert_eq!(eval(&e, &mut page, &read), format!("{name} scrollend 90"), "nested: {nested}");
            // A scroll by script starts and ends at once.
            eval(&e, &mut page, &format!("{doc}.eval(\"{}.scrollTop = 0\"); 0", if name == "a" { "a" } else { "document.documentElement" }));
            wait(&mut page, 30);
            assert_eq!(eval(&e, &mut page, &read), format!("{name} scroll 0,{name} scrollend 0"), "nested: {nested}");
        }
    }
}
