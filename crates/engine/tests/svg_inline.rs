//! Inline `<svg>`: graphics elements are hit through their painted
//! geometry (`pointer-events`), and changes to the content of a drawing
//! show in the next frame.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

fn load(engine: &mut Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    engine.load_html(html, url, Viewport { width: 400.0, height: 300.0 })
}

fn rgb(e: &Engine, page: &Page, x: u32, y: u32) -> (u8, u8, u8) {
    let f = e.snapshot(page);
    let i = ((y * f.width + x) * 4) as usize;
    (f.rgba[i], f.rgba[i + 1], f.rgba[i + 2])
}

fn eval(e: &mut Engine, p: &mut Page, js: &str) -> String {
    e.eval_in_page(p, js).trim_matches(|c| c == '"' || c == '\'').to_string()
}

const STYLE: &str = "<!doctype html><style>body { margin: 0 }</style>";

#[test]
fn attribute_changes_repaint_the_drawing() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=100 height=100><rect id=r width=100 height=100 fill=red /></svg>"));
    assert_eq!(rgb(&e, &p, 50, 50), (255, 0, 0));
    eval(&mut e, &mut p, "document.getElementById('r').setAttribute('fill', 'lime')");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 255, 0));
    eval(&mut e, &mut p, "document.getElementById('r').setAttribute('width', '10')");
    assert_eq!(rgb(&e, &p, 50, 50), (255, 255, 255));
    eval(&mut e, &mut p, "document.querySelector('svg').appendChild(document.createElementNS('http://www.w3.org/2000/svg', 'circle')).setAttribute('r', '100')");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 0, 0));
}

#[test]
fn shapes_hit_through_their_fill_and_stroke() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=200 height=100><rect id=r x=10 y=10 width=40 height=40 stroke-width=20 /><circle id=c cx=150 cy=50 r=30 fill=none stroke=blue stroke-width=10 /></svg>"));
    let at = |e: &mut Engine, p: &mut Page, x: i32, y: i32| eval(e, p, &format!("document.elementFromPoint({x}, {y}).id"));
    assert_eq!(at(&mut e, &mut p, 30, 30), "r");
    // Unpainted stroke, then a painted one.
    assert_eq!(at(&mut e, &mut p, 5, 5), "s");
    eval(&mut e, &mut p, "document.getElementById('r').setAttribute('stroke', 'blue')");
    assert_eq!(at(&mut e, &mut p, 5, 5), "r");
    // The circle's hole is not hit; its ring is.
    assert_eq!(at(&mut e, &mut p, 150, 50), "s");
    assert_eq!(at(&mut e, &mut p, 180, 50), "c");
    eval(&mut e, &mut p, "document.getElementById('c').setAttribute('pointer-events', 'all')");
    assert_eq!(at(&mut e, &mut p, 150, 50), "c");
    eval(&mut e, &mut p, "document.getElementById('c').style.pointerEvents = 'none'");
    assert_eq!(at(&mut e, &mut p, 180, 50), "s");
    assert_eq!(eval(&mut e, &mut p, "getComputedStyle(document.getElementById('c')).pointerEvents"), "none");
}

#[test]
fn use_instances_hit_as_their_use_element() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=200 height=100><defs><rect id=d width=20 height=20 /></defs><use id=u href=#d x=100 y=50 /></svg>"));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(110, 60).id"), "u");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(10, 10).tagName"), "svg");
}

#[test]
fn present_leaves_far_svgs_for_later() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=near width=50 height=50><rect width=50 height=50 fill=red /></svg><div style='height:3000px'></div><svg id=far width=50 height=50><rect width=50 height=50 fill=red /></svg>"));
    p.incr.present_area = Some(rabbithole_engine::gfx::Rect::new(0.0, 0.0, 400.0, 300.0));
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, 1, "only the SVG inside the area is rasterized");
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, 1);
    p.incr.present_area = Some(rabbithole_engine::gfx::Rect::new(0.0, 2900.0, 400.0, 300.0));
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, 2);
    p.incr.present_area = None;
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, 2);
}
