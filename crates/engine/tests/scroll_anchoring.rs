//! CSS Scroll Anchoring for element scroll containers and for layouts that
//! scripts force.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const SCROLLER: &str = "<!doctype html><style>body { margin: 0; height: 3000px } #s { overflow: scroll; width: 300px; height: 300px } #a { height: 100px } #z { height: 800px }</style>\
    <div id=s><div id=c></div><div id=a>anchor</div><div id=z></div></div>";

#[test]
fn an_element_scroller_keeps_its_anchor_in_place() {
    let (e, mut page) = load(SCROLLER);
    let js = "const s = document.getElementById('s'), c = document.getElementById('c'); s.scrollTop = 50; c.style.height = '200px'; const out = [s.scrollTop];\
        s.style.overflowAnchor = 'none'; c.style.height = '300px'; out.push(s.scrollTop); out.join()";
    assert_eq!(eval(&e, &mut page, js), "250,250");
}

#[test]
fn an_adjustment_starts_from_the_offset_before_the_content_shrank() {
    let (e, mut page) = load(
        "<!doctype html><style>#s { overflow: scroll; width: 200px; height: 500px } #c { height: 1500px } #a { height: 1000px; overflow: scroll }</style>\
         <div id=s><div id=c></div><div id=a></div></div>",
    );
    let js = "const s = document.getElementById('s'); s.scrollTop = 1600; document.getElementById('c').style.height = '0'; String(s.scrollTop)";
    assert_eq!(eval(&e, &mut page, js), "100");
}

#[test]
fn scroll_padding_and_empty_boxes_take_part_in_anchor_selection() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 } #s { overflow: auto; height: 500px; width: 300px; scroll-padding-top: 200px } #c { height: 100px } #z { height: 0 } #t { height: 1000px }</style>\
         <div id=s><div id=c></div><div id=z><div id=t></div></div></div>",
    );
    let js = "const s = document.getElementById('s'); s.scrollTop = 50; document.getElementById('c').style.height = '200px'; String(s.scrollTop)";
    assert_eq!(eval(&e, &mut page, js), "150");
}

#[test]
fn absolutely_positioned_contents_of_the_document_can_be_the_anchor() {
    let (e, mut page) = load(
        "<!doctype html><style>body { position: absolute; margin: 0; width: 200px; height: 4000px } #c { height: 100px } #a { height: 100px }</style>\
         <div id=c></div><div id=a></div>",
    );
    eval(&e, &mut page, "document.scrollingElement.scrollTop = 100; ''");
    e.update_rendering(&mut page);
    eval(&e, &mut page, "document.getElementById('c').style.height = '150px'; ''");
    e.update_rendering(&mut page);
    let js = "document.getElementById('a').getBoundingClientRect().y + ' ' + document.scrollingElement.scrollTop";
    assert_eq!(eval(&e, &mut page, js), "0 150");
}

#[test]
fn text_that_rewraps_above_keeps_the_text_in_view_in_place() {
    let (e, mut page) = load("<!doctype html><body style='margin: 0; font: 100px/100px monospace; width: 200px; height: 4000px'>abc <b id=b>def</b> ghi");
    let js = "document.scrollingElement.scrollTop = 150; b.previousSibling.nodeValue = 'abcd efg '; String(document.scrollingElement.scrollTop)";
    assert_eq!(eval(&e, &mut page, js), "250");
}

#[test]
fn text_in_an_inline_that_opts_out_is_not_an_anchor() {
    let (e, mut page) = load("<!doctype html><style>#x { margin-bottom: 50px } #no { overflow-anchor: none } #z { margin-bottom: 300vh }</style><span>out of view</span><div id=x></div><span id=no>excluded <span>nested</span></span><div id=z></div>");
    let js = "scrollTo(0, 50); document.getElementById('x').style.marginBottom = '100px'; String(document.scrollingElement.scrollTop)";
    assert_eq!(eval(&e, &mut page, js), "50");
}

#[test]
fn sticky_offsets_agree_with_the_anchored_scroll_position() {
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } #s { position: relative; overflow: scroll; width: 200px; height: 200px } #z { width: 2000px; height: 2000px } .t { position: sticky; top: 50px; width: 100px; height: 100px }</style><div id=s><div id=z></div></div>");
    let js = "const s = document.getElementById('s'); s.scrollTop = 100; const t = document.createElement('div'); t.className = 't'; s.insertBefore(t, s.firstChild); const o = t.offsetTop; String(o - s.scrollTop)";
    assert_eq!(eval(&e, &mut page, js), "50");
}
