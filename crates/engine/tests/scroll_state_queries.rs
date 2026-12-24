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
    // (A script would lay the page out; change the document behind it.)
    let t = page.doc.element_by_id("t").unwrap();
    page.doc.set_attr(t, "style", Some("width: 10px"));
    let before = layouts(&page);
    e.update_rendering(&mut page);
    assert_eq!(layouts(&page), before);
}

#[test]
fn a_vertical_root_knows_that_the_viewport_scrolls_leftwards() {
    let (e, mut page) = load("<!doctype html><style>:root { container-type: scroll-state; writing-mode: vertical-rl } body { margin: 0; width: 2000px } @container scroll-state(scrollable: left) { #t { --l: left } } @container scroll-state(scrollable: right) { #t { --r: right } }</style><div id=t></div>");
    let sides = "getComputedStyle(t).getPropertyValue('--l') + '|' + getComputedStyle(t).getPropertyValue('--r')";
    let get = |e: &Engine, page: &mut Page| e.eval_in_page(page, sides).trim_matches(|c| c == '\'' || c == '"').to_string();
    assert_eq!(get(&e, &mut page), "left|");
    e.eval_in_page(&mut page, "scrollTo(-500, 0)");
    frame(&e, &mut page);
    assert_eq!(get(&e, &mut page), "left|right");
    e.eval_in_page(&mut page, "scrollTo(-5000, 0)");
    frame(&e, &mut page);
    assert_eq!(get(&e, &mut page), "|right");
}

#[test]
fn an_initial_scroll_target_to_the_left_is_shown() {
    let (e, mut page) = load("<!doctype html><style>:root { writing-mode: vertical-rl } body { margin: 0; width: 3000px } #t { position: absolute; left: -1500px; top: 0; width: 100px; height: 100px; scroll-initial-target: nearest }</style><div id=t></div>");
    let x: f32 = e.eval_in_page(&mut page, "String(scrollX)").trim_matches(|c| c == '\'' || c == '"').parse().unwrap();
    let left: f32 = e.eval_in_page(&mut page, "String(t.getBoundingClientRect().left)").trim_matches(|c| c == '\'' || c == '"').parse().unwrap();
    assert!(x < 0.0 && (0.0..=700.0).contains(&left), "{x} {left}");
}
