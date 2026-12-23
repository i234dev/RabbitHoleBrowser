//! `scroll-initial-target` (CSS Scroll Snap 2).

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let mut page = page;
    e.flush_display_list(&mut page);
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const BOXES: &str = "<!doctype html><style>body { margin: 0 } .s { width: 300px; height: 300px; overflow: scroll; position: relative } .spacer { width: 1000px; height: 1000px } .t { position: absolute; left: 200px; top: 200px; width: 100px; height: 100px; scroll-initial-target: nearest }</style><div class=s id=a><div class=spacer></div><div class=t id=t></div></div>";

#[test]
fn a_container_starts_at_its_target_until_something_else_scrolls_it() {
    let (e, mut page) = load(BOXES);
    let at = "[a.scrollLeft, a.scrollTop].join()";
    assert_eq!(eval(&e, &mut page, at), "200,200");
    assert_eq!(eval(&e, &mut page, "getComputedStyle(t).scrollInitialTarget"), "nearest");
    eval(&e, &mut page, "t.style.display = 'none'; ''");
    e.flush_display_list(&mut page);
    eval(&e, &mut page, "t.style.display = ''; t.style.top = '300px'; ''");
    e.flush_display_list(&mut page);
    assert_eq!(eval(&e, &mut page, at), "200,300");
    eval(&e, &mut page, "a.scrollTo(10, 20); t.style.top = '400px'; ''");
    e.flush_display_list(&mut page);
    assert_eq!(eval(&e, &mut page, at), "10,20");
}

#[test]
fn the_target_is_aligned_as_its_snap_alignment_says() {
    let (e, mut page) = load(&BOXES.replace("nearest }", "nearest; scroll-snap-align: end; scroll-margin: 5px }"));
    // The scrollport is 300px less the scrollbars.
    let expected = "[t.offsetLeft + t.offsetWidth + 5 - a.clientWidth, t.offsetTop + t.offsetHeight + 5 - a.clientHeight].join()";
    let expected = eval(&e, &mut page, expected);
    assert_eq!(eval(&e, &mut page, "[a.scrollLeft, a.scrollTop].join()"), expected);
}

#[test]
fn the_viewport_starts_at_its_target() {
    let (e, mut page) = load("<!doctype html><body style='margin:0'><div style='height: 700px'></div><div id=t style='height: 50px; scroll-initial-target: nearest'></div><div style='height: 2000px'></div>");
    assert_eq!(eval(&e, &mut page, "scrollY"), "700");
}
