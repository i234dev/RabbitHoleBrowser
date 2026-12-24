//! CSS Scroll Snap 2 snap events and the re-snap that follows its target.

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

const CAROUSEL: &str = "<!doctype html><style>#s { overflow: scroll; width: 400px; height: 400px; scroll-snap-type: y mandatory } div div { height: 300px; scroll-snap-align: start }</style>\
    <div id=s><div id=a></div><div id=b></div><div id=c></div><div id=d></div></div>";

#[test]
fn a_change_of_snap_target_fires_the_snap_events() {
    let (e, mut page) = load(CAROUSEL);
    e.update_rendering(&mut page);
    eval(&e, &mut page, "window.log = []; const s = document.getElementById('s'); for (const t of ['scrollsnapchanging', 'scrollsnapchange']) s.addEventListener(t, v => log.push(t + ':' + v.snapTargetBlock.id + ':' + v.snapTargetInline + ':' + (v instanceof SnapEvent))); s.scrollTo(0, 290); ''");
    e.update_rendering(&mut page);
    eval(&e, &mut page, "s.scrollTo(0, 310); ''");
    e.update_rendering(&mut page);
    assert_eq!(eval(&e, &mut page, "log.join()"), "scrollsnapchanging:b:null:true,scrollsnapchange:b:null:true");
}

#[test]
fn a_re_snap_follows_the_snapped_area() {
    let (e, mut page) = load(CAROUSEL);
    e.update_rendering(&mut page);
    eval(&e, &mut page, "const s = document.getElementById('s'); s.scrollTop = 300; ''");
    e.update_rendering(&mut page);
    let js = "const b = document.getElementById('b'); b.parentNode.insertBefore(Object.assign(document.createElement('div'), {}), b); b.parentNode.insertBefore(document.createElement('div'), b); String(s.scrollTop)";
    assert_eq!(eval(&e, &mut page, js), "900");
}

#[test]
fn the_viewport_snaps_with_absolutely_positioned_areas() {
    let (e, mut page) = load(
        "<!doctype html><style>html { overflow: scroll; scroll-snap-type: both mandatory } div { position: absolute; left: 0; top: 0 } .space { width: 4000px; height: 4000px } .t { width: 600px; height: 600px; scroll-snap-align: start } .r { left: 1000px } .b { top: 1000px } body { overflow: scroll; scroll-snap-type: both mandatory }</style>\
         <div class=space></div><div class=t></div><div class='t r'></div><div class='t b'></div><div class='t r b'></div>",
    );
    let js = "const v = document.scrollingElement; v.scrollLeft = 800; const x = v.scrollLeft; scrollTo(0, 0); v.scrollTop = 900; x + ' ' + v.scrollTop";
    assert_eq!(eval(&e, &mut page, js), "1000 1000");
}
