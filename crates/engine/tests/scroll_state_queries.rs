//! `scroll-state()` container queries (CSS Conditional 5).

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    let mut page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    frame(&e, &mut page);
    (e, page)
}

fn frame(e: &Engine, page: &mut Page) {
    e.update_rendering(page);
    e.flush_display_list(page);
}

fn value(e: &Engine, page: &mut Page, id: &str) -> String {
    let js = format!("getComputedStyle({id}).getPropertyValue('--v')");
    e.eval_in_page(page, &js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn a_stuck_sticky_container_matches_its_side() {
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } #s { container-type: scroll-state; position: sticky; bottom: 0 } @container scroll-state(stuck: bottom) { span { --v: yes } }</style><div style='height: 2000px'></div><div id=s><span id=t>x</span></div>");
    assert_eq!(value(&e, &mut page, "t"), "yes");
    e.eval_in_page(&mut page, "scrollTo(0, 5000)");
    frame(&e, &mut page);
    assert_eq!(value(&e, &mut page, "t"), "");
}

#[test]
fn the_selected_snap_target_matches_snapped() {
    let (e, mut page) = load("<!doctype html><style>:root { scroll-snap-type: y mandatory } body { margin: 0 } .c { container-type: scroll-state; scroll-snap-align: start; height: 100px } @container scroll-state(snapped: y) { span { --v: yes } }</style><div style='height: 200px'></div><div class=c><span id=a>a</span></div><div style='height: 800px'></div><div class=c><span id=b>b</span></div><div style='height: 2000px'></div>");
    assert_eq!((value(&e, &mut page, "a"), value(&e, &mut page, "b")), ("yes".into(), String::new()));
    e.eval_in_page(&mut page, "scrollTo(0, 1100)");
    frame(&e, &mut page);
    assert_eq!((value(&e, &mut page, "a"), value(&e, &mut page, "b")), (String::new(), "yes".into()));
}

#[test]
fn the_root_container_knows_where_the_viewport_can_scroll() {
    let (e, mut page) = load("<!doctype html><style>:root { container-type: scroll-state } body { margin: 0 } @container scroll-state(scrollable: bottom) { #t { --v: below } } @container scroll-state(scrollable: top) { #t { --v: above } }</style><div id=t style='height: 3000px'></div>");
    assert_eq!(value(&e, &mut page, "t"), "below");
    e.eval_in_page(&mut page, "scrollTo(0, 5000)");
    frame(&e, &mut page);
    assert_eq!(value(&e, &mut page, "t"), "above");
}

#[test]
fn containers_without_scroll_state_are_not_laid_out_early() {
    let (e, mut page) = load("<!doctype html><style>#c { container-type: inline-size }</style><div id=c><p id=t>x</p></div>");
    let layouts = |page: &Page| page.incr.stats.layout_full + page.incr.stats.layout_incremental;
    e.eval_in_page(&mut page, "t.style.width = '10px'");
    let before = layouts(&page);
    e.update_rendering(&mut page);
    assert_eq!(layouts(&page), before);
}
