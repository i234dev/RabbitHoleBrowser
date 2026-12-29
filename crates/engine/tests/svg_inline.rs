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

/// The icons of a bar that sticks to the window are drawn where they show,
/// also when the page opens far below their place in it.
#[test]
fn present_draws_the_svgs_of_a_stuck_bar() {
    let icon = |id: &str| format!("<svg id={id} style='display:block' width=50 height=50><rect width=50 height=50 fill=red /></svg>");
    let bar = format!("<div style='position:sticky;top:0'>{}</div>", icon("a"));
    // One inside another: the inner one sticks 60 px down in the outer one.
    let nested = format!("<div style='position:sticky;top:0;height:300px'><div style='position:sticky;top:60px'>{}</div></div>", icon("a"));
    // It ends with its section, long before the window.
    let ended = format!("<div style='height:400px'>{bar}</div>");
    for (name, bar, at) in [("bar", bar, Some(25)), ("nested", nested, Some(85)), ("ended", ended, None)] {
        let mut e = engine();
        let mut p = load(&mut e, &format!("{STYLE}{bar}<div style='height:9000px'></div>"));
        e.set_page_scroll(&mut p, 0.0, 5000.0);
        p.incr.present_area = Some(rabbithole_engine::gfx::Rect::new(0.0, 4700.0, 400.0, 900.0));
        e.present(&mut p);
        assert_eq!(p.incr.svg_rasters, u64::from(at.is_some()), "{name}");
        let Some(y) = at else { continue };
        let mut c = rabbithole_engine::gfx::Canvas::new(400, 300);
        e.render(&p, &mut c, 0.0, 5000.0);
        assert_eq!(c.data[y * 400 + 25] & 0xff_ffff, 0xff0000, "{name}: the icon shows");
    }
}

#[test]
fn animated_svg_content_updates_pixels_and_hit_testing_without_rebuilding_the_page() {
    use std::time::Duration;
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>svg{{display:block}}rect{{animation:move 20s linear infinite}}\
        @keyframes move{{0%,10%{{transform:translateX(1px)}}40%,to{{transform:translateX(101px)}}}}</style>\
        <svg id=s width=250 height=60><rect width=40 height=40 fill=red /></svg>"));
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 20, 20), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(20,20).localName"), "rect");
    let before = p.incr.stats.clone();
    e.start -= Duration::from_secs(10);
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 120, 20), (255, 0, 0));
    assert_ne!(rgb(&e, &p, 20, 20), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(120,20).localName"), "rect");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(20,20).id"), "s");
    if std::env::var("RH_NO_PAINT_PATCH").as_deref() != Ok("1") {
        assert_eq!(before.layout_full, p.incr.stats.layout_full);
        assert_eq!(before.layout_incremental, p.incr.stats.layout_incremental);
        assert_eq!(before.display_lists, p.incr.stats.display_lists);
    }
}

#[test]
fn deferred_svg_animation_draws_the_latest_frame_once_it_enters_the_painted_area() {
    use std::time::Duration;
    use rabbithole_engine::gfx::Rect;
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>svg{{display:block}}g{{animation:move 20s linear infinite}}\
        @keyframes move{{from{{transform:translateX(1px)}}35%,to{{transform:translateX(101px)}}}}</style>\
        <div style='height:3000px'></div><svg width=250 height=60><g><rect width=40 height=40 fill=red /></g></svg>"));
    p.incr.present_area = Some(Rect::new(0.0, 0.0, 400.0, 300.0));
    e.tick(&mut p);
    for _ in 0..5 {
        e.start -= Duration::from_secs(2);
        e.tick(&mut p);
        e.present(&mut p);
    }
    assert_eq!(p.incr.svg_rasters, 0);
    p.incr.present_area = Some(Rect::new(0.0, 2900.0, 400.0, 300.0));
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, 1);
    let mut c = rabbithole_engine::gfx::Canvas::new(400, 300);
    e.render(&p, &mut c, 0.0, 2900.0);
    let row = &c.data[120 * 400..121 * 400];
    assert_ne!(row[230], row[120], "painted at {:?}", row.iter().position(|v| *v != row[230]));
    assert_eq!(row[20], row[230]);
}

#[test]
fn an_animated_clip_path_updates_other_elements_paint_and_hits() {
    use std::time::Duration;
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>svg{{display:block}}#m{{animation:move 20s linear infinite}}\
        @keyframes move{{0%,10%{{transform:translateX(1px)}}40%,80%{{transform:translateX(98px)}}}}\
        section{{background:red;width:210px;height:60px;clip-path:url(#m)}}</style>\
        <svg width=210 height=40><defs><clipPath id=m><rect width=40 height=40 /></clipPath></defs>\
        <rect width=4 height=4 fill=blue /></svg><section id=panel></section>"));
    e.tick(&mut p);
    e.present(&mut p);
    let at = |e: &mut Engine, p: &mut Page, x| eval(e, p, &format!("document.elementFromPoint({x},60).id"));
    assert_eq!(rgb(&e, &p, 20, 60), (255, 0, 0));
    assert_eq!(at(&mut e, &mut p, 20), "panel");
    let before = p.incr.stats.clone();
    e.start -= Duration::from_secs(10);
    e.tick(&mut p);
    e.present(&mut p);
    assert_ne!(rgb(&e, &p, 20, 60), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 120, 60), (255, 0, 0));
    assert_ne!(at(&mut e, &mut p, 20), "panel");
    assert_eq!(at(&mut e, &mut p, 120), "panel");
    if std::env::var("RH_NO_PAINT_PATCH").as_deref() != Ok("1") {
        assert_eq!(before.layout_full, p.incr.stats.layout_full);
        assert_eq!(before.layout_incremental, p.incr.stats.layout_incremental);
        assert!(p.incr.stats.display_lists > before.display_lists);
    }
}

#[test]
fn calculated_stroke_width_updates_style_pixels_and_pointer_geometry() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=100 height=100><rect id=r x=20 y=20 width=50 height=50 fill=none stroke=red /></svg>"));
    let setup = "const r = document.getElementById('r'), m = r.attributeStyleMap;
        m.set('stroke-width', new CSSMathSum(CSS.px(7), CSS.px(5)));
        getComputedStyle(r).strokeWidth";
    assert_eq!(eval(&mut e, &mut p, setup), "12px");
    assert_eq!(rgb(&e, &p, 16, 45), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(16, 45).id"), "r");
    assert_eq!(eval(&mut e, &mut p, "m.set('stroke-width', CSS.px(-5)); getComputedStyle(r).strokeWidth"), "0px");
    assert_eq!(rgb(&e, &p, 16, 45), (255, 255, 255));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(16, 45).id"), "s");
}

#[test]
fn non_scaling_stroke_uses_svg_units_before_outer_css_transforms() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<div style='transform:scale(2);transform-origin:top left'>\
        <svg id=s width=100 height=100><rect id=r x=20 y=20 width=50 height=50 fill=none stroke=red stroke-width=12 vector-effect=non-scaling-stroke /></svg></div>"));
    assert_eq!(rgb(&e, &p, 31, 70), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 22, 70), (255, 255, 255));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(31, 70).id"), "r");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(22, 70).id"), "s");
}

#[test]
fn non_scaling_stroke_keeps_width_and_dashes_in_the_viewport() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=200 height=100 viewBox='0 0 100 100' preserveAspectRatio=none>\
        <path id=r d='M20 20 H80 V80' fill=none stroke=red stroke-width=12 stroke-dasharray='20 20' vector-effect=non-scaling-stroke /></svg>"));
    for (x, y, hit) in [(50, 15, true), (50, 10, false), (70, 20, false), (155, 30, true), (150, 30, false)] {
        assert_eq!(rgb(&e, &p, x, y), if hit { (255, 0, 0) } else { (255, 255, 255) }, "{x},{y}");
        let js = format!("document.elementFromPoint({x}, {y}).id");
        assert_eq!(eval(&mut e, &mut p, &js), if hit { "r" } else { "s" }, "{x},{y}");
    }
}

#[test]
fn vector_effect_added_after_paint_uses_the_new_viewport_on_resize() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=100 height=100 viewBox='0 0 50 50'>\
        <path id=r d='M20 5 V45' stroke=red stroke-width=8 /></svg>"));
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 33, 50), (255, 0, 0));
    eval(&mut e, &mut p, "document.getElementById('r').style.vectorEffect = 'non-scaling-stroke'");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 33, 50), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 37, 50), (255, 0, 0));
    eval(&mut e, &mut p, "document.getElementById('s').style.cssText = 'width:200px;height:200px'");
    e.present(&mut p);
    for (x, hit) in [(73, false), (77, true)] {
        assert_eq!(rgb(&e, &p, x, 50), if hit { (255, 0, 0) } else { (255, 255, 255) });
        let js = format!("document.elementFromPoint({x},50).id");
        assert_eq!(eval(&mut e, &mut p, &js), if hit { "r" } else { "s" });
    }
}

#[test]
fn animated_translate_keeps_the_css_dimensions_of_an_svg_rect() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>rect{{width:80px;height:60px;animation:move 20s linear forwards}}\
        @keyframes move{{from{{translate:0 0}}to{{translate:40px 30px}}}}</style>\
        <svg id=s width=200 height=200><rect id=r fill=red /></svg>"));
    eval(&mut e, &mut p, "document.getAnimations()[0].finish()");
    e.tick(&mut p);
    e.present(&mut p);
    for (x,y,hit) in [(35, 40, false), (45, 28, false), (45, 35, true), (118, 88, true), (123, 80, false), (115, 93, false)] {
        assert_eq!(rgb(&e, &p, x, y), if hit { (255, 0, 0) } else { (255, 255, 255) }, "{x},{y}");
        let js = format!("document.elementFromPoint({x},{y}).id");
        assert_eq!(eval(&mut e, &mut p, &js), if hit { "r" } else { "s" }, "{x},{y}");
    }
}

fn drawing(e: &mut Engine, attrs: &str, body: &str) -> Page {
    let vp = Viewport { width: 400.0, height: 300.0 };
    let svg = format!("<svg xmlns='{}' {attrs}>{body}</svg>", rabbithole_dom::Namespace::SVG);
    let response = rabbithole_engine::net::Response {
        from: None,
        url: Url::parse("https://example.test/drawing.svg").unwrap(),
        opaque: false,
        status: 200,
        content_type: "image/svg+xml".into(),
        charset: Some("utf-8".into()),
        body: svg.into_bytes(),
        headers: Vec::new(),
        status_text: None,
    };
    let loaded = e.loader.load_response(response, vp);
    e.build_page(loaded, vp)
}

#[test]
fn svg_document_loads_parser_scripts_by_href_in_document_order() {
    let mut e = engine();
    let mut p = drawing(&mut e, "xmlns:xlink='http://www.w3.org/1999/xlink'", r#"
        <script>var ran = [];</script>
        <script href="data:text/javascript,ran.push(1)" xlink:href="data:text/javascript,ran.push(99)"
                src="data:text/javascript,ran.push(98)" onload="ran.push(2)">ran.push(97)</script>
        <script xlink:href="data:text/javascript,ran.push(3)"/>
        <script src="data:text/javascript,ran.push(96)">ran.push(4)</script>
        <script>ran.push(5)</script>"#);
    assert_eq!(eval(&mut e, &mut p, "ran.join(',')"), "1,2,3,4,5");
}

#[test]
fn svg_parser_scripts_keep_external_csp_checks_and_html_src_semantics() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <script>var ran = [];</script>
        <script href="data:text/javascript,ran.push(98)" src="data:text/javascript,ran.push(1)"></script>
        <meta http-equiv=Content-Security-Policy content="script-src 'unsafe-inline'">
        <svg>
            <script href="data:text/javascript,ran.push(99)" onerror="ran.push(2)">ran.push(97)</script>
            <script>ran.push(3)</script>
        </svg>"#);
    assert_eq!(eval(&mut e, &mut p, "ran.join(',')"), "1,2,3");
}

#[test]
fn svg_percentage_geometry_hits_the_laid_out_size_before_presentation() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<div id=host style='width:120px;height:80px'>\
        <svg id=s style='display:block;width:100%;height:100%'>\
        <rect id=r x='50%' width='50%' height='100%' fill='red'/></svg></div>"));
    let at = |e: &mut Engine, p: &mut Page, x| eval(e, p, &format!("document.elementFromPoint({x},40).id"));
    assert_eq!(at(&mut e, &mut p, 90), "r");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 90, 40), (255, 0, 0));
    eval(&mut e, &mut p, "document.getElementById('host').style.width='240px'");
    assert_eq!(at(&mut e, &mut p, 90), "s");
    assert_eq!(at(&mut e, &mut p, 200), "r");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 90, 40), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 200, 40), (255, 0, 0));
    assert_eq!(at(&mut e, &mut p, 90), "s");
    assert_eq!(at(&mut e, &mut p, 200), "r");
}

#[test]
fn svg_subpixel_width_does_not_inflate_the_height_of_the_raster() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s style='width:.01px;height:400px'><rect width='100%' height='100%'/></svg>"));
    let root = p.doc.element_by_id("s").unwrap();
    let size = |p: &Page| (p.images[&root].width, p.images[&root].height);
    assert_eq!(size(&p), (1, 400));
    e.present(&mut p);
    assert_eq!(size(&p), (1, 400));
}

#[test]
fn svg_document_paints_and_hit_tests_the_root_viewport() {
    let mut e = engine();
    let mut p = drawing(&mut e, "", "<rect id='r' width='90%' height='80%' fill='red'/>");
    assert_eq!(rgb(&e, &p, 350, 230), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 370, 230), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 300, 250), (255, 255, 255));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(350, 230).id"), "r");
    eval(&mut e, &mut p, "document.getElementById('r').style.fill = 'lime'");
    assert_eq!(rgb(&e, &p, 350, 230), (0, 255, 0));
}

#[test]
fn svg_document_honors_explicit_size_and_view_box() {
    let mut e = engine();
    let mut p = drawing(&mut e, "width='80' height='60' viewBox='0 0 8 6'",
        "<style>rect { fill: blue }</style><rect id='r' x='1' y='1' width='6' height='4'/>");
    assert_eq!(rgb(&e, &p, 20, 45), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 72, 45), (255, 255, 255));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(20, 45).id"), "r");
    assert_eq!(eval(&mut e, &mut p, "document.documentElement.localName + ':' + document.body"), "svg:null");
}

#[test]
fn svg_uses_css_color_functions_in_attributes_and_styles() {
    let mut e = engine();
    let mut p = drawing(&mut e, "", "<rect id='r' x='10' y='10' width='60' height='60' \
        fill='color(srgb 0 1 0)' style='stroke:hwb(240 0% 0%);stroke-width:6'/>");
    assert_eq!(rgb(&e, &p, 30, 30), (0, 255, 0));
    assert_eq!(rgb(&e, &p, 11, 30), (0, 0, 255));
    eval(&mut e, &mut p, "document.getElementById('r').style.fill = 'oklab(1 0 0)'");
    assert_eq!(rgb(&e, &p, 30, 30), (255, 255, 255));
}

#[test]
fn svg_dash_percentages_follow_the_view_box_and_hit_the_painted_pixels() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=200 height=200 viewBox='0 0 200 200'>\
        <path id=p d='M0 25H200' stroke='red' stroke-width='12' stroke-dasharray='calc(20% + 10px) 25%' stroke-dashoffset='-5%'/></svg>"));
    let probe = |e: &mut Engine, p: &mut Page, y, cases: &[(u32, bool)]| {
        for &(x, hit) in cases {
            assert_eq!(rgb(e, p, x, y), if hit { (255, 0, 0) } else { (255, 255, 255) }, "{x},{y}");
            let js = format!("document.elementFromPoint({x}, {y}).id");
            assert_eq!(eval(e, p, &js), if hit { "p" } else { "s" }, "{x},{y}");
        }
    };
    probe(&mut e, &mut p, 25, &[(6, false), (12, true), (58, true), (62, false), (112, true)]);
    eval(&mut e, &mut p, "document.getElementById('s').setAttribute('viewBox', '0 0 100 100')");
    e.present(&mut p);
    probe(&mut e, &mut p, 50, &[(6, false), (12, true), (62, true), (72, false), (112, false), (122, true)]);
}

fn assert_svg_clip(e: &mut Engine, p: &mut Page, cases: &[(u32, u32, bool)]) {
    for &(x, y, hit) in cases {
        assert_eq!(rgb(e, p, x, y), if hit { (255, 0, 0) } else { (255, 255, 255) }, "{x},{y}");
        let js = format!("document.elementFromPoint({x}, {y}).id");
        assert_eq!(eval(e, p, &js), if hit { "r" } else { "s" }, "{x},{y}");
    }
}

#[test]
fn svg_clip_unions_children_with_separate_winding_rules() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=150 height=100>\
        <clipPath id=c clip-rule='evenodd'>\
          <path d='M0 0H80V80H0Z M15 15H65V65H15Z'/>\
          <path clip-rule='nonzero' fill-rule='evenodd' d='M40 0H120V80H40Z M55 15H105V65H55Z'/>\
          <rect x=120 width=20 height=80 visibility='hidden'/>\
        </clipPath><rect id=r width=150 height=100 clip-path='url(#c)' fill=red /></svg>"));
    assert_svg_clip(&mut e, &mut p, &[(10, 30, true), (20, 30, false), (50, 30, true), (90, 30, true), (130, 30, false)]);
}

#[test]
fn nested_svg_clips_intersect_the_union_and_each_child_in_its_own_space() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=150 height=100>\
        <defs><rect id=a width=80 height=80 /></defs>\
        <clipPath id=outer clip-path='url(#crop)'>\
          <use href='#a' x=10 clip-path='url(#half)'/>\
          <rect x=60 width=60 height=80 clip-path='inset(0 10px 0 10px)'/>\
        </clipPath>\
        <clipPath id=half clipPathUnits='objectBoundingBox'><rect width='.5' height='1'/></clipPath>\
        <clipPath id=crop><rect x=20 width=80 height=60 /></clipPath>\
        <rect id=r width=150 height=100 clip-path='url(#outer)' fill=red /></svg>"));
    assert_svg_clip(&mut e, &mut p, &[(15, 30, false), (26, 30, true), (48, 30, true), (55, 30, false),
        (65, 30, false), (75, 30, true), (105, 30, false), (75, 70, false)]);
}

#[test]
fn svg_clip_invalid_children_and_cycles_are_bounded() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=100 height=100>\
        <clipPath id=bad><g><rect width=100 height=100 /></g></clipPath>\
        <clipPath id=loop><rect width=50 height=100 clip-path='url(#loop)' /></clipPath>\
        <rect id=r width=100 height=100 clip-path='url(#bad)' fill=red /></svg>"));
    assert_svg_clip(&mut e, &mut p, &[(15, 15, false)]);
    eval(&mut e, &mut p, "document.getElementById('r').style.clipPath = 'url(#loop)'");
    e.present(&mut p);
    assert_svg_clip(&mut e, &mut p, &[(15, 15, true), (65, 15, false)]);
    eval(&mut e, &mut p, "document.getElementById('r').style.clipPath = 'url(#missing)'");
    e.present(&mut p);
    assert_svg_clip(&mut e, &mut p, &[(15, 15, true), (65, 15, true)]);
}

#[test]
fn svg_text_clips_follow_glyphs_and_keep_their_counters_open() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=160 height=100>\
        <clipPath id=c><text x=20 y=75 font-family=sans-serif font-size=72>\
          <tspan stroke=red stroke-width=30 fill=none>O</tspan></text></clipPath>\
        <rect id=r width=160 height=100 clip-path='url(#c)' fill=red /></svg>"));
    let pixels = e.snapshot(&p);
    let spans: Vec<_> = (0..160).filter(|x| {
        let i = (50 * pixels.width + x) as usize * 4;
        pixels.rgba[i + 1] < 16
    }).collect();
    let (a, b) = (*spans.first().unwrap(), *spans.last().unwrap());
    assert!(b - a > 20);
    assert_svg_clip(&mut e, &mut p, &[(a + 1, 50, true), ((a + b) / 2, 50, false), (b - 1, 50, true), (b + 3, 50, false)]);
}

#[test]
fn path_length_calibrates_dash_lengths_and_offsets_for_paint_and_hits() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=120 height=80>\
        <path id=p d='M10 15H110' pathLength=10 stroke=red stroke-width=8 stroke-dasharray='2 3' stroke-dashoffset='1'/>\
        <rect id=r x=10 y=40 width=100 height=20 fill=none pathLength=12 stroke=red stroke-width=8 stroke-dasharray='1 1'/></svg>"));
    let probe = |e: &mut Engine, p: &mut Page, id, y, cases: &[(u32, bool)]| {
        for &(x, hit) in cases {
            assert_eq!(rgb(e, p, x, y), if hit { (255, 0, 0) } else { (255, 255, 255) }, "{x},{y}");
            let js = format!("document.elementFromPoint({x}, {y}).id");
            assert_eq!(eval(e, p, &js), if hit { id } else { "s" }, "{x},{y}");
        }
    };
    probe(&mut e, &mut p, "p", 15, &[(17, true), (23, false), (47, false), (55, true), (72, false)]);
    probe(&mut e, &mut p, "r", 40, &[(17, true), (33, false), (47, false), (55, true), (72, false)]);
    eval(&mut e, &mut p, "document.getElementById('p').setAttribute('pathLength', '0')");
    e.present(&mut p);
    probe(&mut e, &mut p, "p", 15, &[(23, true), (47, true)]);
    eval(&mut e, &mut p, "document.getElementById('p').setAttribute('pathLength', '-1')");
    e.present(&mut p);
    probe(&mut e, &mut p, "p", 15, &[(17, false), (19, true), (20, true), (22, false)]);
}

#[test]
fn css_path_length_overrides_the_svg_attribute_and_resolves_lengths() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=120 height=80>\
        <g style='path-length:4px'><path id=p d='M10 15H110' pathLength=100 stroke=red stroke-width=8 stroke-dasharray='1 1'/></g></svg>"));
    let length = |e: &mut Engine, p: &mut Page| eval(e, p, "getComputedStyle(document.getElementById('p')).getPropertyValue('path-length')");
    assert_eq!(length(&mut e, &mut p), "100px");
    let valid = "['none','0','12px','2em','calc(2px + 3px)','calc(-2px)'].every(v => CSS.supports('path-length',v))";
    let invalid = "['10','1e2','-1px','10%','calc(1px + 5%)','calc(infinity)','calc(0)','auto'].some(v => CSS.supports('path-length',v))";
    assert_eq!(eval(&mut e, &mut p, valid), "true");
    assert_eq!(eval(&mut e, &mut p, invalid), "false");
    assert_eq!(rgb(&e, &p, 17, 15), (255, 255, 255));
    eval(&mut e, &mut p, "document.getElementById('p').style.cssText = '--k:5px;path-length:calc(2 * var(--k))'");
    e.present(&mut p);
    assert_eq!(length(&mut e, &mut p), "10px");
    assert_eq!(rgb(&e, &p, 17, 15), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(17,15).id"), "p");
    eval(&mut e, &mut p, "document.getElementById('p').style.setProperty('path-length', 'none')");
    e.present(&mut p);
    assert_eq!(length(&mut e, &mut p), "none");
    assert_eq!(rgb(&e, &p, 17, 15), (255, 255, 255));
}

#[test]
fn css_path_length_interpolates_without_changing_the_geometry() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=120 height=80>\
        <path id=p d='M10 15H110' stroke=red stroke-width=8 stroke-dasharray='1 1'/></svg>"));
    eval(&mut e, &mut p, "var path = document.getElementById('p');
        var tween = path.animate([{pathLength:'5px'}, {pathLength:'15px'}], {duration:1000,fill:'both'});
        tween.pause(); tween.currentTime=500");
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(eval(&mut e, &mut p, "getComputedStyle(path).getPropertyValue('path-length')"), "10px");
    assert_eq!(eval(&mut e, &mut p, "path.getTotalLength()"), "100");
    assert_eq!(rgb(&e, &p, 17, 15), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 23, 15), (255, 255, 255));
    eval(&mut e, &mut p, "tween.currentTime = 0");
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 23, 15), (255, 0, 0));
}

#[test]
fn css_path_length_resolves_units_and_serializes_specified_values() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=120 height=80><path id=p style='font-size:12px'/></svg>"));
    for (input, specified, computed) in [
        ("none", "none", "none"),
        ("0", "0px", "0px"),
        ("2em", "2em", "24px"),
        ("2rem", "2rem", "32px"),
        ("calc(1px + 2px)", "calc(3px)", "3px"),
        ("calc(-1px)", "calc(-1px)", "0px"),
    ] {
        let js = format!("var path = document.getElementById('p');
            path.style.setProperty('path-length', '{input}');
            path.style.getPropertyValue('path-length') + '/' + getComputedStyle(path).getPropertyValue('path-length')");
        assert_eq!(eval(&mut e, &mut p, &js), format!("{specified}/{computed}"), "{input}");
    }
}

#[test]
fn svg_stroke_calculations_keep_percentages_and_resolve_font_lengths() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=200 height=200>\
        <path id=p d='M10 60H190' stroke=red style='font-size:20px;stroke-width:calc(10% + 1em);\
        stroke-dasharray:calc(20% + 1em) 20;stroke-dashoffset:calc(10% - 5px)'/></svg>"));
    let probe = |e: &mut Engine, p: &mut Page, x, y, hit| {
        assert_eq!(rgb(e, p, x, y), if hit { (255, 0, 0) } else { (255, 255, 255) }, "{x},{y}");
        let js = format!("document.elementFromPoint({x}, {y}).id");
        assert_eq!(eval(e, p, &js), if hit { "p" } else { "s" }, "{x},{y}");
    };
    probe(&mut e, &mut p, 30, 43, true);
    probe(&mut e, &mut p, 30, 38, false);
    probe(&mut e, &mut p, 60, 60, false);
    probe(&mut e, &mut p, 80, 60, true);
    let css = eval(&mut e, &mut p, "var path = document.getElementById('p'), cs = getComputedStyle(path);
        [cs.strokeWidth,cs.strokeDasharray,cs.strokeDashoffset].join('/')");
    assert_eq!(css, "calc(10% + 20px)/calc(20% + 20px), 20px/calc(10% - 5px)");
    let specified = eval(&mut e, &mut p, "path.style.strokeDasharray = '10pt 20% 30pc 40in'; path.style.strokeDasharray");
    assert_eq!(specified, "10pt, 20%, 30pc, 40in");
    eval(&mut e, &mut p, "path.style.strokeDasharray='none'; document.getElementById('s').setAttribute('viewBox','0 0 100 100')");
    e.present(&mut p);
    probe(&mut e, &mut p, 30, 93, true);
    probe(&mut e, &mut p, 30, 87, false);
}

#[test]
fn svg_paint_order_validates_and_serializes_the_omitted_suffix() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=120 height=100>
        <g paint-order='markers stroke fill' fill='blue' stroke='red' stroke-width='16'>
          <rect id='p' x='20' y='20' width='60' height='60' paint-order='fill fill'/>
        </g></svg>"));
    let css = |e: &mut Engine, p: &mut Page| eval(e, p, "[box.style.paintOrder, getComputedStyle(box).paintOrder].join('/')");
    eval(&mut e, &mut p, "var box = document.getElementById('p')");
    assert_eq!(css(&mut e, &mut p), "/markers stroke");
    assert_eq!(rgb(&e, &p, 22, 40), (0, 0, 255));
    let invalid = "['normal stroke','stroke stroke','fill markers fill','markers, stroke','notstroke'].some(v => CSS.supports('paint-order',v))";
    assert_eq!(eval(&mut e, &mut p, invalid), "false");
    eval(&mut e, &mut p, "box.style.paintOrder='FILL stroke markers'; box.style.paintOrder='markers normal'");
    assert_eq!(css(&mut e, &mut p), "fill/fill");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 22, 40), (255, 0, 0));
    eval(&mut e, &mut p, "box.style.setProperty('--order','stroke markers fill'); box.style.paintOrder='var(--order)'");
    assert_eq!(css(&mut e, &mut p), "var(--order)/stroke markers");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 22, 40), (0, 0, 255));
    let rules = eval(&mut e, &mut p, "var rule = document.styleSheets[0].cssRules[0].style;
        rule.paintOrder='stroke fill'; rule.paintOrder='fill fill';
        rule.strokeDasharray='1 2'; rule.strokeDasharray='-1 2';
        rule.setProperty('path-length','4px'); rule.setProperty('path-length','7');
        [rule.paintOrder,rule.strokeDasharray,rule.getPropertyValue('path-length')].join('/')");
    assert_eq!(rules, "stroke/1, 2/4px");
    eval(&mut e, &mut p, "box.style.paintOrder='initial'");
    assert_eq!(css(&mut e, &mut p), "initial/normal");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 22, 40), (255, 0, 0));
}

#[test]
fn svg_paint_order_applies_to_the_stroked_outlines_of_text_runs() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=180 height=130>
        <text id='t' x='12' y='100' font-family='sans-serif' font-size='100' fill='blue'
         stroke='red' stroke-width='8'><tspan>O</tspan></text></svg>"));
    let colors = |e: &Engine, p: &Page| {
        let f = e.snapshot(p);
        let mut red = 0;
        let mut blue = 0;
        for px in f.rgba.chunks_exact(4) {
            if px[..3] == [255, 0, 0] { red += 1; }
            if px[..3] == [0, 0, 255] { blue += 1; }
        }
        (red, blue)
    };
    let (front, covered) = colors(&e, &p);
    assert!(front > 100, "a filled glyph must still paint its stroke");
    eval(&mut e, &mut p, "var label = document.getElementById('t'); label.setAttribute('paint-order','stroke')");
    e.present(&mut p);
    let (behind, fill) = colors(&e, &p);
    assert!(behind > 100 && behind < front && fill > covered);
    eval(&mut e, &mut p, "label.setAttribute('stroke-width','0')");
    e.present(&mut p);
    let (zero, plain) = colors(&e, &p);
    assert_eq!(zero, 0);
    assert!(plain >= fill);
    eval(&mut e, &mut p, "label.setAttribute('fill','none'); label.setAttribute('stroke-width','8')");
    e.present(&mut p);
    let (outline, blue) = colors(&e, &p);
    assert_eq!(blue, 0);
    assert!(outline > behind);
    eval(&mut e, &mut p, "label.setAttribute('stroke-width','2')");
    e.present(&mut p);
    let (narrow, _) = colors(&e, &p);
    assert!(narrow > 0 && narrow < outline);
    // A stroke reaches into the viewport even when the glyph lies outside.
    eval(&mut e, &mut p, "label.setAttribute('x','-1'); label.setAttribute('text-anchor','end'); label.setAttribute('stroke-width','28')");
    e.present(&mut p);
    let (edge, _) = colors(&e, &p);
    assert!(edge > 10);
    // Only the last glyphs are in view. Culling offscreen outlines must
    // preserve their advances and the positions of the visible glyphs.
    eval(&mut e, &mut p, "label.setAttribute('x','160'); label.setAttribute('text-anchor','end');
        label.setAttribute('font-size','24'); label.setAttribute('stroke-width','2'); label.textContent='O'.repeat(800)");
    e.present(&mut p);
    let (tail, _) = colors(&e, &p);
    assert!(tail > 100, "long runs must retain the final glyphs");
}

#[test]
fn svg_shape_dimensions_resolve_in_the_nearest_user_space() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=300 height=160>
        <svg id=nested x=20 width=120 height=80 viewBox='0 0 60 40'>
          <g id=group width=200 style='width:30%'>
            <rect id=r width=18 fill=red style='font-size:10px;width:calc(50% + 1em);height:50%'/>
          </g>
        </svg></svg>"));
    let sizes = |e: &mut Engine, p: &mut Page| eval(e, p, "[cr.width, cr.height, cr.inlineSize, cr.blockSize].join('/')");
    let other = eval(&mut e, &mut p, "var id = s => document.getElementById(s), r = id('r'), v = id('nested'), g = id('group');
        var cr = getComputedStyle(r), cv = getComputedStyle(v), cg = getComputedStyle(g);
        [getComputedStyle(id('s')).width, cv.width, cv.height, cg.width, cg.height].join('/')");
    assert_eq!(other, "300px/auto/auto/30%/auto");
    assert_eq!(sizes(&mut e, &mut p), "40px/20px/40px/20px");
    let probe = |e: &mut Engine, p: &mut Page, x: u32, painted| {
        let js = format!("document.elementFromPoint({x}, 10).id === 'r'");
        assert_eq!(eval(e, p, &js), if painted { "true" } else { "false" });
        e.present(p);
        assert_eq!(rgb(e, p, x, 10), if painted { (255, 0, 0) } else { (255, 255, 255) });
    };
    probe(&mut e, &mut p, 96, true);
    probe(&mut e, &mut p, 104, false);
    eval(&mut e, &mut p, "v.setAttribute('viewBox','0 0 120 80')");
    assert_eq!(sizes(&mut e, &mut p), "70px/40px/70px/40px");
    probe(&mut e, &mut p, 85, true);
    probe(&mut e, &mut p, 96, false);
    eval(&mut e, &mut p, "g.style.display='none'");
    assert_eq!(eval(&mut e, &mut p, "[cr.width,cr.height].join('/')"), "calc(50% + 10px)/50%");
    eval(&mut e, &mut p, "g.style.display=''; r.style.width='auto'");
    assert_eq!(sizes(&mut e, &mut p), "0px/40px/0px/40px");
    probe(&mut e, &mut p, 32, false);
    eval(&mut e, &mut p, "r.style.width=''");
    assert_eq!(sizes(&mut e, &mut p), "18px/40px/18px/40px");
    probe(&mut e, &mut p, 32, true);
}

#[test]
fn svg_shape_dimensions_validate_attributes_and_follow_nested_viewports() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=root width=240 height=120>
        <svg id=n width='50%' height='50%'>
          <rect id=r width='-10%' height='-10px'/><image id=i width='50%'/><foreignObject id=f width='25%'/>
        </svg></svg>"));
    let sizes = |e: &mut Engine, p: &mut Page| eval(e, p, "[r.width.baseVal.value, r.height.baseVal.value, cr.width, cr.height, ci.width, cf.width].join('/')");
    eval(&mut e, &mut p, "var id = s => document.getElementById(s), r = id('r');
        var cr = getComputedStyle(r), ci = getComputedStyle(id('i')), cf = getComputedStyle(id('f'))");
    assert_eq!(sizes(&mut e, &mut p), "0/0/0px/0px/60px/30px");
    eval(&mut e, &mut p, "id('n').setAttribute('width','80'); r.setAttribute('width','50%'); r.setAttribute('height','25%')");
    assert_eq!(sizes(&mut e, &mut p), "40/15/40px/15px/40px/20px");
    eval(&mut e, &mut p, "r.style.display='none'");
    assert_eq!(eval(&mut e, &mut p, "[cr.width,cr.height].join('/')"), "50%/25%");
}

#[test]
fn svg_shape_dimensions_keep_cssom_bbox_and_paint_in_user_units() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=120 height=60 viewBox='0 0 120 60' style='zoom:2'>
        <rect id=r width='2em' height='10' style='font-size:12px' fill='red'/>
        </svg>"));
    let dims = |e: &mut Engine, p: &mut Page| eval(e, p, "[cs.width, cr.width, cr.height, r.getBBox().width, r.getBBox().height, r.width.baseVal.value].join('/')");
    eval(&mut e, &mut p, "var r = document.getElementById('r'), s = document.getElementById('s'), cr = getComputedStyle(r), cs = getComputedStyle(s)");
    assert_eq!(dims(&mut e, &mut p), "120px/24px/10px/24/10/24");
    assert_eq!(rgb(&e, &p, 46, 10), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 52, 10), (255, 255, 255));
    eval(&mut e, &mut p, "r.style.width='calc(25% + 5px)'; r.style.height='calc(20% + 1px)'");
    assert_eq!(dims(&mut e, &mut p), "120px/35px/13px/35/13/24");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 66, 22), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 76, 22), (255, 255, 255));
    eval(&mut e, &mut p, "r.style.width='auto'; r.style.height='auto'");
    assert_eq!(dims(&mut e, &mut p), "120px/0px/0px/0/0/24");
}

#[test]
fn svg_calculated_positions_follow_viewbox_changes_and_explicit_zero() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg id=s width=240 height=120 viewBox='0 0 120 60'>
        <rect id=r x='calc(10% + 1em)' y='calc(50% - 5px)' style='font-size:8px' width=40 height=20 fill='red'/>
        </svg>"));
    let probe = |e: &mut Engine, p: &mut Page, x: u32, y: u32, inside| {
        let js = format!("document.elementFromPoint({x}, {y}).id === 'r'");
        assert_eq!(eval(e, p, &js), if inside { "true" } else { "false" });
        e.present(p);
        assert_eq!(rgb(e, p, x, y), if inside { (255, 0, 0) } else { (255, 255, 255) });
    };
    let origin = |e: &mut Engine, p: &mut Page| eval(e, p, "[r.getBBox().x, r.getBBox().y].join('/')");
    eval(&mut e, &mut p, "var s = document.getElementById('s'), r = document.getElementById('r')");
    assert_eq!(origin(&mut e, &mut p), "20/25");
    probe(&mut e, &mut p, 42, 52, true);
    probe(&mut e, &mut p, 36, 52, false);
    eval(&mut e, &mut p, "s.setAttribute('viewBox','0 0 240 120')");
    assert_eq!(origin(&mut e, &mut p), "32/55");
    probe(&mut e, &mut p, 36, 57, true);
    probe(&mut e, &mut p, 36, 52, false);
    eval(&mut e, &mut p, "r.setAttribute('x','25'); r.setAttribute('y','33'); r.style.x='0px'; r.style.y='calc(5% - 8px)'");
    assert_eq!(origin(&mut e, &mut p), "0/-2");
    assert_eq!(eval(&mut e, &mut p, "[getComputedStyle(r).x, r.x.baseVal.value, r.y.baseVal.value].join('/')"), "0px/25/33");
    probe(&mut e, &mut p, 3, 5, true);
    eval(&mut e, &mut p, "r.style.removeProperty('x'); r.style.removeProperty('y')");
    assert_eq!(origin(&mut e, &mut p), "25/33");
    probe(&mut e, &mut p, 3, 5, false);
}

#[test]
fn svg_mixed_radii_and_centers_share_geometry_with_paint() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=100 height=100 viewBox='0 0 100 100' style='zoom:2'>
        <circle id=c cx=2 cy=2 r=1 fill='blue' style='cx:calc(30% + 12px); cy:calc(50% - 2px); r:calc(10% + 1px)'/>
        <rect id=r x=60 y=60 width=30 height=30 rx=2 ry=1 fill='red' style='rx:calc(10% + 3px);ry:auto'/>
        </svg>"));
    let circle = eval(&mut e, &mut p, "var c = document.getElementById('c'), r = document.getElementById('r'), b = c.getBBox();
        [Math.round(b.x), Math.round(b.y), Math.round(b.width), Math.round(b.height), c.r.baseVal.value].join('/')");
    assert_eq!(circle, "31/37/22/22/1");
    assert_eq!(rgb(&e, &p, 84, 96), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 110, 96), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 123, 123), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 149, 123), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "r.isPointInFill({x:61,y:61})"), "false");
    eval(&mut e, &mut p, "r.style.rx='0px'");
    assert_eq!(eval(&mut e, &mut p, "r.isPointInFill({x:61,y:61})"), "true");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 123, 123), (255, 0, 0));
}

#[test]
fn svg_comparison_lengths_resolve_in_the_nearest_user_space() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=130 height=80 style='zoom:2' viewBox='0 0 130 80'>
        <svg id=s x=8 width=100 height=60 viewBox='0 0 100 60'>
          <rect id=r x=2 y=3 width=4 height=6 fill=red
             style='x:calc(10px + min(40%, 38px));y:max(25%, 20px);width:clamp(10px,25%,50px);height:min(40px,50%)'/>
        </svg></svg>"));
    let probe = |e: &mut Engine, p: &mut Page| eval(e, p, "var r = document.getElementById('r'), b = r.getBBox();
        [b.x, b.y, b.width, b.height, getComputedStyle(r).width, document.elementFromPoint(120,50).id==='r'].join('/')");
    assert_eq!(probe(&mut e, &mut p), "48/20/25/30/25px/true");
    assert_eq!(rgb(&e, &p, 120, 50), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 21, 12), (255, 255, 255));
    eval(&mut e, &mut p, "document.getElementById('s').setAttribute('viewBox','0 0 200 120')");
    assert_eq!(probe(&mut e, &mut p), "48/30/50/40/50px/false");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 120, 50), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 80, 50), (255, 0, 0));
}

#[test]
fn svg_use_and_nested_positions_follow_the_cascade_and_animated_zero() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>
        #u{{animation:move 20s linear forwards}}
        @keyframes move{{from{{x:50px}} to{{x:0px}}}}
        </style><svg width=200 height=100>
        <defs><rect id=d width=20 height=20 fill=blue /></defs>
        <use id=u href=#d x=60 style='y:calc(10% + 2px)'/>
        <svg id=n width=40 height=40 x=4 style='x:calc(50% + 8px);y:10%'>
          <rect width=20 height=20 fill=red />
        </svg></svg>"));
    eval(&mut e, &mut p, "document.getAnimations()[0].finish()");
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 5, 15), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 65, 15), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 110, 15), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "var u = document.getElementById('u'), m = document.getElementById('n').getCTM();
        [u.getBBox().x, u.getBBox().y, u.x.baseVal.value, document.elementFromPoint(5,15).id, m.e, m.f].join('/')"), "0/12/60/u/108/10");
}

#[test]
fn svg_geometry_declarations_reject_invalid_lengths_and_clamp_calculations() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=200 height=100>
        <rect id=r x=10 y=10 width=80 height=60 rx=20 ry=20 fill=red />
        <ellipse id=v cx=150 cy=30 rx=10 ry=20 style='--dy:3px;cy:calc(10% + var(--dy))'/>
        </svg>"));
    let invalid = eval(&mut e, &mut p, "var r = document.getElementById('r'), v = document.getElementById('v');
        ['x','y','cx','cy','r','rx','ry'].every(function (key) {
          var bad = ['7', '1px 5px', 'none', 'calc(0)', 'calc-size(any, 10px)'];
          if (key !== 'rx' && key !== 'ry') bad.push('auto');
          if (key[0] === 'r') bad.push('-5px', '-15%');
          r.style.setProperty(key, '0');
          return bad.every(function (s) {
            r.style.setProperty(key,s);
            return !CSS.supports(key,s) && r.style.getPropertyValue(key) === '0px';
          });
        })");
    assert_eq!(invalid, "true");
    assert_eq!(eval(&mut e, &mut p, "CSS.supports('x','-1px') && CSS.supports('cy','-5%') && CSS.supports('rx','auto') && CSS.supports('ry','calc(1px - 2em)')"), "true");
    assert_eq!(eval(&mut e, &mut p, "r.style.cssText='rx:calc(1px - 10px);ry:auto'; [getComputedStyle(r).rx, r.rx.baseVal.value, r.isPointInFill({x:11,y:11})].join('/')"), "0px/20/true");
    assert_eq!(eval(&mut e, &mut p, "Math.round(v.getBBox().y)"), "-7");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 11, 11), (255, 0, 0));
}

#[test]
fn svg_markers_follow_page_rules_and_live_changes_without_creating_hit_targets() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <style>.marked {{ marker-start: url('#cap') }}</style>
        <svg id="icon" width="100" height="80">
          <defs><marker id="cap" markerUnits="userSpaceOnUse" markerWidth="20" markerHeight="20">
            <rect id="decoration" width="20" height="20" fill="red"/>
          </marker></defs>
          <path id="line" d="M10 10H70" fill="none" stroke="blue" class="marked"/>
        </svg>"##));
    assert_eq!(rgb(&e, &p, 20, 20), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(20, 20).id"), "icon");
    eval(&mut e, &mut p, "document.getElementById('decoration').setAttribute('fill', 'lime')");
    assert_eq!(rgb(&e, &p, 20, 20), (0, 255, 0));
    eval(&mut e, &mut p, "document.getElementById('line').style.setProperty('marker-start', 'none')");
    assert_eq!(rgb(&e, &p, 20, 20), (255, 255, 255));
}

#[test]
fn svg_marker_shorthand_validates_serializes_and_tracks_longhands() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=120 height=60>
        <marker id='Cap' markerUnits='userSpaceOnUse' markerWidth='10' markerHeight='10'>
          <rect width='10' height='10' fill='blue'/>
        </marker>
        <path id='p' d='M10 10H40H70' fill='none'/>
        </svg>"));
    eval(&mut e, &mut p, "var path = document.getElementById('p'), s = path.style, cs = getComputedStyle(path)");
    let css = |e: &mut Engine, p: &mut Page| eval(e, p, "[s.marker,s.markerStart,s.markerMid,s.markerEnd,cs.marker].join('/')");
    assert_eq!(css(&mut e, &mut p), "////none");
    assert_eq!(eval(&mut e, &mut p, "['auto','none url(#Cap)','url(#a) url(#b)','url(\"#a\" 2)','bogus(\"#a\")'].some(v => CSS.supports('marker', v) || CSS.supports('marker-mid', v))"), "false");
    assert_eq!(eval(&mut e, &mut p, "CSS.supports('marker','url(#Cap)') && CSS.supports('marker-mid','NoNe')"), "true");
    eval(&mut e, &mut p, "s.marker = 'url(#Cap)'; s.markerMid = 'none none'; s.marker = 'auto'");
    assert_eq!(css(&mut e, &mut p), [r##"url("#Cap")"##; 5].join("/"));
    e.present(&mut p);
    for x in [15, 45, 75] { assert_eq!(rgb(&e, &p, x, 15), (0, 0, 255)); }
    eval(&mut e, &mut p, "s.markerMid = 'NoNe'");
    assert_eq!(css(&mut e, &mut p), r##"/url("#Cap")/none/url("#Cap")/"##);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 15, 15), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 45, 15), (255, 255, 255));
    assert_eq!(eval(&mut e, &mut p, "s.setProperty('marker','none','important'); [s.cssText,s.getPropertyPriority('marker-mid')].join('/')"), "marker: none !important;/important");
    eval(&mut e, &mut p, "s.removeProperty('marker')");
    assert_eq!(css(&mut e, &mut p), "////none");
    let urls = eval(&mut e, &mut p, r#"s.marker = 'url(pins.svg#Cap)';
        const absolute = 'url("' + new URL('pins.svg#Cap', document.URL).href + '")';
        s.marker === 'url("pins.svg#Cap")' && cs.marker === absolute && cs.markerStart === absolute"#);
    assert_eq!(urls, "true");
    let rule = eval(&mut e, &mut p, "var rule = document.styleSheets[0].cssRules[0].style;
        rule.marker='url(#Cap)'; rule.markerEnd='auto'; var initial=rule.markerEnd;
        rule.markerMid='none'; [initial,rule.marker,rule.markerMid,rule.markerStart].join('/')");
    assert_eq!(rule, r##"url("#Cap")//none/url("#Cap")"##);
}

#[test]
fn svg_markers_inherit_and_resolve_variables_after_the_cascade() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<svg width=120 height=60>
        <marker id='Cap' markerUnits='userSpaceOnUse' markerWidth='10' markerHeight='10'>
          <rect id='capRect' width='10' height='10' fill='context-stroke'/>
        </marker>
        <g marker-start='url(#Cap)' stroke='blue'>
          <path id='p' d='M10 10H40H70' marker-start='none' style='marker-start:inherit'/>
        </g></svg>"));
    let init = eval(&mut e, &mut p, "var path = document.getElementById('p'), s = path.style, cs = getComputedStyle(path);
        [cs.markerStart,cs.markerMid,getComputedStyle(document.getElementById('capRect')).fill].join('/')");
    assert_eq!(init, r##"url("#Cap")/none/context-stroke"##);
    assert_eq!(rgb(&e, &p, 15, 15), (0, 0, 255));
    eval(&mut e, &mut p, "s.setProperty('--m','url(#Cap)'); s.marker = 'var(--m)'");
    assert_eq!(eval(&mut e, &mut p, "[s.marker,cs.marker].join('/')"), r##"var(--m)/url("#Cap")"##);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 75, 15), (0, 0, 255));
    eval(&mut e, &mut p, "s.setProperty('--m','none')");
    assert_eq!(eval(&mut e, &mut p, "cs.marker"), "none");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 75, 15), (255, 255, 255));
}

#[test]
fn svg_css_path_overrides_attributes_in_geometry_hits_and_repaints() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>.route {{ d: path('m 10 5 h 35') }}</style>
        <svg id='canvas' width='120' height='80'>
          <marker id='flag' markerWidth='10' markerHeight='10' markerUnits='userSpaceOnUse'>
            <rect width='10' height='10' fill='blue'/>
          </marker>
          <path id='route' class='route' d='M10 60H100' fill='none' stroke='red' stroke-width='4' marker-end='url(#flag)'/>
        </svg>"));
    eval(&mut e, &mut p, "var route = document.getElementById('route'), s = route.style, cs = getComputedStyle(route)");
    let geom = |e: &mut Engine, p: &mut Page| eval(e, p, "[cs.d,route.getTotalLength(),route.getBBox().y,route.getAttribute('d')].join('/')");
    assert_eq!(geom(&mut e, &mut p), r#"path("M 10 5 H 45")/35/5/M10 60H100"#);
    assert_eq!(rgb(&e, &p, 50, 10), (0, 0, 255));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(22,5).id"), "route");
    assert_eq!(rgb(&e, &p, 22, 60), (255, 255, 255));
    let specified = eval(&mut e, &mut p, r#"s.d = "path('m20,30  h50.00')"; s.d = "path('M0 0 L40')"; s.d"#);
    assert_eq!(specified, r#"path("m 20 30 h 50")"#);
    assert_eq!(geom(&mut e, &mut p), r#"path("M 20 30 H 70")/50/30/M10 60H100"#);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 75, 35), (0, 0, 255));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(22,5).id"), "canvas");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(22,30).id"), "route");
    eval(&mut e, &mut p, "s.d = 'none'");
    assert_eq!(eval(&mut e, &mut p, "cs.d"), "none");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 22, 30), (255, 255, 255));
    eval(&mut e, &mut p, "s.removeProperty('d'); route.removeAttribute('class')");
    assert_eq!(geom(&mut e, &mut p), r#"path("M 10 60 H 100")/90/60/M10 60H100"#);
}

#[test]
fn svg_css_path_validates_complete_commands_and_resolves_inheritance() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="120" height="80">
          <g id="g" style="d:path('m10 30 h40')" stroke="red" stroke-width="4">
            <path id="a" d="M0 10 H60" style="d:inherit"/>
            <path id="b"/>
          </g>
        </svg>"#));
    let probe = |e: &mut Engine, p: &mut Page| eval(e, p, "[getComputedStyle(a).d, getComputedStyle(b).d, a.getTotalLength()].join('/')");
    eval(&mut e, &mut p, "var a = document.getElementById('a'), b = document.getElementById('b'), g = document.getElementById('g')");
    assert_eq!(probe(&mut e, &mut p), r#"path("M 10 30 H 50")/none/40"#);
    assert_eq!(rgb(&e, &p, 30, 30), (255, 0, 0));
    let valid = eval(&mut e, &mut p, r#"CSS.supports('d', "path('M0 0L10 20')") && CSS.supports('d','none') && !['auto','M0 0',"path('')","path('M0 0L')","path('L0 0')","path(evenodd, 'M0 0')","path('M0 0') none"].some(v => CSS.supports('d', v))"#);
    assert_eq!(valid, "true");
    eval(&mut e, &mut p, r#"g.style.setProperty('--route', "path('m10 50 h80')"); g.style.d='var(--route)'"#);
    assert_eq!(probe(&mut e, &mut p), r#"path("M 10 50 H 90")/none/80"#);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 30, 50), (255, 0, 0));
    let arc = eval(&mut e, &mut p, r#"a.style.d = "path('m5 7a10 15 30 019 3')"; getComputedStyle(a).d"#);
    assert_eq!(arc, r#"path("M 5 7 A 10 15 30 0 1 14 10")"#);
    eval(&mut e, &mut p, "a.style.d = 'initial'");
    assert_eq!(eval(&mut e, &mut p, "getComputedStyle(a).d"), "none");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 30, 10), (255, 255, 255));
}

#[test]
fn svg_d_interpolation_updates_geometry_markers_and_hit_regions() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg id="canvas" width="140" height="90">
          <marker id="tip" markerWidth="10" markerHeight="10" markerUnits="userSpaceOnUse">
            <rect width="10" height="10" fill="blue"/>
          </marker>
          <path id="line" d="M10 80 H40" stroke="red" stroke-width="4" marker-end="url(#tip)"/>
        </svg>"#));
    eval(&mut e, &mut p, r#"var line = document.getElementById('line'),
        tween = line.animate([{d:"path('m10 10 h40')"}, {d:"path('M30 50 H110')"}], {duration:1000,fill:'both'});
        tween.pause(); tween.currentTime=500"#);
    e.tick(&mut p);
    e.present(&mut p);
    let sample = |e: &mut Engine, p: &mut Page| eval(e, p,
        "[getComputedStyle(line).d, line.getTotalLength(), document.elementFromPoint(60,30).id].join('/')");
    assert_eq!(sample(&mut e, &mut p), r#"path("M 20 30 H 80")/60/line"#);
    assert_eq!(rgb(&e, &p, 60, 30), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 85, 35), (0, 0, 255));
    eval(&mut e, &mut p, "tween.currentTime=0");
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(sample(&mut e, &mut p), r#"path("M 10 10 H 50")/40/canvas"#);
    assert_eq!(rgb(&e, &p, 85, 35), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 55, 15), (0, 0, 255));
    eval(&mut e, &mut p, "tween.cancel()");
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(sample(&mut e, &mut p), r#"path("M 10 80 H 40")/30/canvas"#);
}

#[test]
fn svg_d_interpolation_preserves_arc_flags_and_distinguishes_line_commands() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
      <style>
        @keyframes arc {{ from {{ d:path('m0 0a10 15 20 0 1 50 40') }} to {{ d:path('M20 30 A20 25 40 1 0 90 60') }} }}
        @keyframes line {{ from {{ d:path('M20 20 H50') }} to {{ d:path('M20 20 V80') }} }}
        #curve {{ animation: arc 2s linear -1s paused }}
        #first {{ animation: line 2s linear -0.5s paused }}
        #last {{ animation: line 2s linear -1.5s paused }}
      </style><svg width="100" height="100"><path id="curve"/><path id="first"/><path id="last"/></svg>"#));
    assert_eq!(eval(&mut e, &mut p, "['curve','first','last'].map(id => getComputedStyle(document.getElementById(id)).d).join('/')"),
        r#"path("M 10 15 A 15 20 30 1 1 70 50")/path("M 20 20 H 50")/path("M 20 20 V 80")"#);
}

#[test]
fn current_color_in_svg_paint_expressions_repaints_after_ancestor_changes() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>.lime {{ color:lime }}</style>
        <div id="parent" style="color:red">
          <svg width="120" height="80">
            <rect x="20" y="20" width="80" height="40"
              fill="color-mix(in hsl, transparent 0%, currentColor 100%)"
              style="stroke:color-mix(in srgb, currentColor 50%, blue);stroke-width:10"/>
          </svg>
        </div>"#));
    assert_eq!(rgb(&e, &p, 30, 30), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 20, 30), (128, 0, 128));
    eval(&mut e, &mut p, "var host = document.getElementById('parent'); host.style.color = ''; host.classList.add('lime')");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 30, 30), (0, 255, 0));
    assert_eq!(rgb(&e, &p, 20, 30), (0, 128, 128));
}

#[test]
fn svg_zoom_changes_stroke_paint_and_hits_at_a_constant_layout_size() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <div style="padding-left:12px;padding-top:8px">
          <div id="host" style="zoom:2">
            <svg id="drawing" width="50" height="50" viewBox="0 0 10 10">
              <path id="line" d="M1 5H9" stroke="red" stroke-width="10" vector-effect="non-scaling-stroke"/>
            </svg>
          </div>
        </div>"#));
    let hit = |e: &mut Engine, p: &mut Page| eval(e, p, "[50,58,66].map(y => document.elementFromPoint(60,y).id).join('/')");
    assert_eq!(hit(&mut e, &mut p), "line/line/line");
    assert_eq!(rgb(&e, &p, 60, 50), (255, 0, 0));
    eval(&mut e, &mut p, "var host = document.getElementById('host'), drawing = document.getElementById('drawing');
        host.style.zoom = '1'; drawing.style.width = drawing.style.height = '100px'");
    // Read before presentation, with the original 100 by 100 content box.
    assert_eq!(hit(&mut e, &mut p), "drawing/line/drawing");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 60, 50), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 60, 58), (255, 0, 0));
    eval(&mut e, &mut p, "drawing.style.cssText='zoom:2;width:50px;height:50px'");
    assert_eq!(hit(&mut e, &mut p), "line/line/line");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 60, 66), (255, 0, 0));
}

#[test]
fn svg_zoom_keeps_lengths_in_user_units_in_a_percentage_viewport() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg id="drawing" style="width:80px;height:40px;zoom:2">
          <rect id="percent" width="50%" height="100%" fill="blue"/>
          <rect id="fixed" x="10" y="4" width="15" height="12" fill="red"/>
        </svg>"#));
    assert_eq!(eval(&mut e, &mut p, "[42,70,95].map(x => document.elementFromPoint(x,20).id).join('/')"), "fixed/percent/drawing");
    assert_eq!(rgb(&e, &p, 42, 20), (255, 0, 0));
    assert_eq!(rgb(&e, &p, 70, 20), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 95, 20), (255, 255, 255));
}

#[test]
fn svg_zoom_below_one_is_distinct_from_the_viewbox_scale() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg id="drawing" width="200" height="100" viewBox="0 0 20 10" style="zoom:50%">
          <path id="line" d="M0 5H20" style="stroke:blue;stroke-width:20px;vector-effect:non-scaling-stroke"/>
        </svg>"#));
    assert_eq!(eval(&mut e, &mut p, "[17,25,33].map(y => document.elementFromPoint(60,y).id).join('/')"), "drawing/line/drawing");
    assert_eq!(rgb(&e, &p, 60, 25), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 60, 33), (255, 255, 255));
}

const VECTOR_LINE: &str = "data:image/svg+xml,%3Csvg viewBox='0 0 50 50'%3E%3Cpath d='M0 25H50' stroke='lime' stroke-width='50' vector-effect='non-scaling-stroke'/%3E%3C/svg%3E";

#[test]
fn svg_image_zoom_distinguishes_cached_images_of_the_same_pixel_size() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>
          img {{ display:block; width:100px; height:100px; background:red }}
          .twice {{ width:50px; height:50px; zoom:2 }}
        </style>
        <img id="a" class="twice" src="{VECTOR_LINE}"><img id="b" src="{VECTOR_LINE}">"#));
    let samples = |p: &Page, e: &Engine| [10, 50, 90, 110, 150, 190].map(|y| rgb(e, p, 50, y));
    let green = (0, 255, 0);
    let red = (255, 0, 0);
    assert_eq!(samples(&p, &e), [green, green, green, red, green, red]);
    eval(&mut e, &mut p, "document.getElementById('a').className=''; document.getElementById('b').className='twice'");
    e.present(&mut p);
    assert_eq!(samples(&p, &e), [red, green, red, green, green, green]);
}

#[test]
fn svg_image_zoom_applies_to_single_and_repeated_background_tiles() {
    let mut e = engine();
    let p = load(&mut e, &format!(r#"{STYLE}
        <style>
          section {{ zoom:2 }}
          div {{ width:100px; height:50px; background:red url("{VECTOR_LINE}") 0 0/50% 100% }}
          .single {{ background-repeat:no-repeat }}
        </style><section><div></div><div class="single"></div></section>"#));
    for (x,y) in [(25,10), (125,10), (125,90), (25,110), (25,190)] {
        assert_eq!(rgb(&e, &p, x, y), (0, 255, 0), "background at {x},{y}");
    }
    assert_eq!(rgb(&e, &p, 125, 150), (255, 0, 0));
}

#[test]
fn svg_text_visibility_reacts_to_page_css_on_individual_spans() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>.hidden {{ visibility:hidden }} .show {{ visibility:visible }}</style>
        <svg id="s" width="300" height="90">
          <text x="10" y="65" font-size="54" class="hidden">H<tspan id="part" class="show" x="125">H</tspan></text>
        </svg>"#));
    let dark = |e: &Engine, p: &Page| e.snapshot(p).rgba.chunks_exact(4).filter(|px| px[0] == 0).count();
    let hit = |e: &mut Engine, p: &mut Page| eval(e, p, "[20,135].map(x => document.elementFromPoint(x,50).id).join('/')");
    assert_eq!(hit(&mut e, &mut p), "s/part");
    assert!(dark(&e, &p) > 20);
    eval(&mut e, &mut p, "var part = document.getElementById('part'); part.classList.remove('show')");
    e.present(&mut p);
    assert_eq!(hit(&mut e, &mut p), "s/s");
    assert_eq!(dark(&e, &p), 0);
    eval(&mut e, &mut p, "part.classList.add('show')");
    e.present(&mut p);
    assert_eq!(hit(&mut e, &mut p), "s/part");
    assert!(dark(&e, &p) > 20);
}

#[test]
fn svg_text_transform_follows_page_css_without_changing_the_dom_or_the_next_span() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>.upper {{ text-transform: uppercase }}</style>
        <svg width="320" height="90">
          <text id="line" x="5" y="65" font-size="54" class="upper"><tspan id="one">ßﬃ</tspan><tspan id="two" x="240">a</tspan></text>
        </svg>"#));
    let image = e.snapshot(&p);
    assert_eq!(eval(&mut e, &mut p, "var line = document.getElementById('line'); line.textContent"), "ßﬃa");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(248,52).id"), "two");
    eval(&mut e, &mut p, "line.style.textTransform='none'");
    e.present(&mut p);
    assert!(image.rgba != e.snapshot(&p).rgba);
    eval(&mut e, &mut p, "document.getElementById('one').textContent='SSFFI'; document.getElementById('two').textContent='A'");
    e.present(&mut p);
    assert!(image.rgba == e.snapshot(&p).rgba);
}

#[test]
fn svg_text_opacity_tracks_css_without_removing_character_hits() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>.dim {{ opacity:.5 }}</style>
        <svg width="200" height="90">
          <text x="15" y="65" font-size="54"><tspan id="part" class="dim">H</tspan></text>
        </svg>"#));
    let minimum = |e: &Engine, p: &Page| e.snapshot(p).rgba.chunks_exact(4).map(|p| p[0]).min().unwrap();
    assert!((126..=129).contains(&minimum(&e, &p)));
    eval(&mut e, &mut p, "var part = document.getElementById('part'); part.style.opacity='0'");
    e.present(&mut p);
    assert_eq!(minimum(&e, &p), 255);
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(25,50).id"), "part");
    eval(&mut e, &mut p, "part.style.opacity='1'");
    e.present(&mut p);
    assert_eq!(minimum(&e, &p), 0);
}

#[test]
fn svg_paint_server_transforms_follow_css_before_template_inheritance() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <style>.stretch {{ transform:scale(2) }}</style>
        <svg width="100" height="100">
          <linearGradient id="lg" gradientTransform="scale(1)">
            <stop offset=".5" stop-color="lime"/><stop offset=".5" stop-color="red"/>
          </linearGradient>
          <linearGradient id="g" href="#lg"/>
          <pattern id="pt" patternUnits="userSpaceOnUse" width="100" height="100" patternTransform="scale(1)">
            <rect width="100" height="100" fill="red"/><rect width="50" height="100" fill="lime"/>
          </pattern>
          <pattern id="pat" href="#pt"/>
          <rect width="100" height="50" fill="url(#g) blue"/>
          <rect y="50" width="100" height="50" fill="url(#pat) blue"/>
        </svg>"##));
    let check = |e: &Engine, p: &Page, c| {
        assert_eq!(rgb(e, p, 75, 25), c, "gradient");
        assert_eq!(rgb(e, p, 75, 75), c, "pattern");
    };
    check(&e, &p, (255, 0, 0));
    eval(&mut e, &mut p, "var lg=document.getElementById('lg'), pt=document.getElementById('pt');
        lg.setAttribute('class','stretch'); pt.style.transform='translate(0px,0px) scale(2)'");
    e.present(&mut p);
    check(&e, &p, (0, 255, 0));
    eval(&mut e, &mut p, "lg.style.transform=pt.style.transform='scale(0)'");
    e.present(&mut p);
    check(&e, &p, (0, 0, 255));
    eval(&mut e, &mut p, "lg.setAttribute('gradientTransform', 'scale(2)');
        pt.setAttribute('patternTransform', 'scale(2)');
        lg.style.transform=pt.style.transform='none'");
    e.present(&mut p);
    check(&e, &p, (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "getComputedStyle(lg).transform + ' ' + getComputedStyle(pt).transform"), "none none");
    eval(&mut e, &mut p, "lg.style.transform=pt.style.transform=''; lg.removeAttribute('class')");
    e.present(&mut p);
    check(&e, &p, (0, 255, 0));
}

#[test]
fn svg_paint_server_fallback_tracks_missing_and_reinserted_templates() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <svg id="icon" width="100" height="100">
          <g id="templates">
            <linearGradient id="source"><stop stop-color="lime"/></linearGradient>
            <pattern id="tile" width="1" height="1"><rect width="100" height="100" fill="lime"/></pattern>
          </g>
          <linearGradient id="g" href="#source"/>
          <pattern id="pat" href="#tile"/>
          <pattern id="local" href="#tile" width="1" height="1"><rect width="100" height="100" fill="lime"/></pattern>
          <rect width="100" height="30" fill="url(#g) blue"/>
          <rect y="30" width="100" height="30" fill="url(#pat) blue"/>
          <rect y="60" width="100" height="30" fill="url(#local) red"/>
        </svg>"##));
    let check = |e: &Engine, p: &Page, c| {
        assert_eq!(rgb(e, p, 15, 15), c, "gradient");
        assert_eq!(rgb(e, p, 15, 45), c, "pattern");
        assert_eq!(rgb(e, p, 15, 75), (0, 255, 0), "independent local tile");
    };
    check(&e, &p, (0, 255, 0));
    eval(&mut e, &mut p, "var templates=document.getElementById('templates'); templates.remove()");
    e.present(&mut p);
    check(&e, &p, (0, 0, 255));
    eval(&mut e, &mut p, "document.getElementById('icon').appendChild(templates)");
    e.present(&mut p);
    check(&e, &p, (0, 255, 0));
}

#[test]
fn svg_color_longhands_support_colors_and_resolve_on_the_paint_target() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <style>
          #layer {{ fill-color: lime; stroke-color: currentColor }}
          #box {{ color: blue; stroke-width: 10px }}
        </style>
        <svg width="100" height="100">
          <g id="layer"><rect id="box" x="10" y="10" width="80" height="80"/></g>
        </svg>"##));
    assert_eq!(eval(&mut e, &mut p, "['stroke-color','fill-color'].every(k =>
        CSS.supports(k,'green') && CSS.supports(k,'currentColor') && CSS.supports(k,'var(--c)') &&
        !CSS.supports(k,'none') && !CSS.supports(k,'3px') && !CSS.supports(k,'url(#id) red'))"), "true");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 255, 0));
    assert_eq!(rgb(&e, &p, 10, 50), (0, 0, 255));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box');
        var colors=()=>['fill-color','stroke-color'].map(k=>getComputedStyle(b).getPropertyValue(k)).join('/');
        colors()"), "rgb(0, 255, 0)/rgb(0, 0, 255)");
    eval(&mut e, &mut p, "b.style.cssText='--c:red;stroke-color:var(--c);fill-color:blue;stroke-color:invalid'");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 10, 50), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "colors()"), "rgb(0, 0, 255)/rgb(255, 0, 0)");
    eval(&mut e, &mut p, "b.style.cssText='fill-color:red;fill:lime;stroke-color:lime;stroke:red'");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 255, 0));
    assert_eq!(rgb(&e, &p, 10, 50), (255, 0, 0));
    assert_eq!(eval(&mut e, &mut p, "colors()"), "rgb(0, 255, 0)/rgb(255, 0, 0)");
}

#[test]
fn svg_color_longhands_change_url_fallbacks_without_replacing_the_paint_server() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <svg width="100" height="100">
          <linearGradient id="lg"><stop stop-color="lime"/></linearGradient>
          <g fill="url(#lg) red"><rect id="box" x="10" y="10" width="80" height="80"
             stroke="url(#lg) red" stroke-width="10" style="fill-color:blue;stroke-color:blue"/></g>
        </svg>"##));
    assert_eq!(rgb(&e, &p, 50, 50), (0, 255, 0));
    assert_eq!(rgb(&e, &p, 10, 50), (0, 255, 0));
    eval(&mut e, &mut p, "document.getElementById('lg').remove()");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 10, 50), (0, 0, 255));
}

#[test]
fn animated_svg_color_longhands_paint_and_cancel_without_changing_the_declaration() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="100" height="100">
          <rect id="box" x="10" y="10" width="80" height="80" stroke-width="10"
             style="fill-color:red;stroke-color:blue"/>
        </svg>"#));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box');
        var a=b.animate([{strokeColor:'blue',fillColor:'red'},{strokeColor:'red',fillColor:'blue'}],1000);
        a.pause(); a.currentTime=500;
        getComputedStyle(b).getPropertyValue('stroke-color')"), "rgb(128, 0, 128)");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 10, 50), (128, 0, 128));
    assert_eq!(rgb(&e, &p, 50, 50), (128, 0, 128));
    assert_eq!(eval(&mut e, &mut p, "a.cancel(); a.playState"), "idle");
    // Run the frame's animation step without forcing a computed-style read.
    e.tick(&mut p);
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 10, 50), (0, 0, 255));
    assert_eq!(rgb(&e, &p, 50, 50), (255, 0, 0));
}

#[test]
fn svg_color_longhands_preserve_typed_color_identity_and_url_serialization() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <svg width="100" height="100">
          <rect id="box" style="fill:url('#lg') lime; fill-color:blue;stroke-color:red" width="100" height="100"/>
        </svg>"##));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box');
        var c=getComputedStyle(b); c.fill + '/' + c.getPropertyValue('fill-color')"),
        "url(\"#lg\") rgb(0, 0, 255)/rgb(0, 0, 255)");
    assert_eq!(eval(&mut e, &mut p, "[b.attributeStyleMap.get('stroke-color').constructor.name,
        String(b.attributeStyleMap.get('stroke-color')), c.stroke].join('/')"),
        "CSSStyleValue/red/rgb(255, 0, 0)");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 0, 255));
}

#[test]
fn svg_color_longhands_transition_once_and_start_at_the_shorthand_color() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="100" height="100">
          <rect id="box" x="10" y="10" width="80" height="80" stroke-width="10" style="stroke:blue;transition:all 100s linear"/>
        </svg>"#));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box'); getComputedStyle(b).stroke;
        b.style.setProperty('stroke-color', 'red'); getComputedStyle(b).stroke;
        var list=b.getAnimations(); list.map(a=>a.transitionProperty).join(',')"), "stroke-color");
    assert_eq!(eval(&mut e, &mut p, "list[0].pause(); list[0].currentTime=50000;
        getComputedStyle(b).getPropertyValue('stroke-color')"), "rgb(128, 0, 128)");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 10, 50), (128, 0, 128));
}

#[test]
fn svg_radial_focal_radius_changes_repaint_existing_references() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <svg width="100" height="100">
          <radialGradient id="base" gradientUnits="userSpaceOnUse" cx="50" cy="50" r="50">
            <stop stop-color="lime"/><stop offset="1" stop-color="blue"/>
          </radialGradient>
          <radialGradient id="g" href="#base"/>
          <rect width="100" height="100" fill="url(#g)"/>
        </svg>"##));
    let before = rgb(&e, &p, 70, 50);
    assert!(before.2 > 80);
    eval(&mut e, &mut p, "var g=document.getElementById('base'); g.fr.baseVal.value=25");
    assert_eq!(rgb(&e, &p, 70, 50), (0, 255, 0));
    eval(&mut e, &mut p, "g.removeAttribute('fr')");
    assert_eq!(rgb(&e, &p, 70, 50), before);
}

#[test]
fn toggling_a_nested_or_instanced_viewbox_updates_paint_and_hits_together() {
    for (viewport, target) in [
        ("<svg id='v' overflow='visible'><rect id='front' width='40' height='40' fill='lime'/></svg>", "front"),
        ("<symbol id='v'><rect width='40' height='40' fill='lime'/></symbol><use id='copy' href='#v'/>", "copy"),
    ] {
        let mut e = engine();
        let mut p = load(&mut e, &format!("{STYLE}<svg width=40 height=40>
            <rect id='back' width='40' height='40' fill='red'/>{viewport}</svg>"));
        for (vb, visible) in [("0 0 40 40", true), ("0 0 0 40", false), ("0 0 40 20", true), ("0 0 40 0", false)] {
            eval(&mut e, &mut p, &format!("document.getElementById('v').setAttribute('viewBox','{vb}')"));
            assert_eq!(rgb(&e, &p, 20, 20), if visible { (0, 255, 0) } else { (255, 0, 0) }, "{viewport} {vb}");
            assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(20,20).id"),
                if visible { target } else { "back" }, "{viewport} {vb}");
        }
    }
}

#[test]
fn svg_opacity_math_computes_for_attributes_styles_and_typed_values() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="100" height="100"><g style="--fade:15%;fill-opacity:calc(var(--fade) + 10%)">
          <rect id="box" x="10" y="10" width="80" height="80" stroke="black" stroke-width="10"
             stroke-opacity="clamp(10%, 50%, 80%)" />
        </g></svg>"#));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box'), s=b.style,
        val=k=>getComputedStyle(b).getPropertyValue(k);
        [val('fill-opacity'),val('stroke-opacity')].join('/')"), "0.25/0.5");
    assert!((190..=192).contains(&rgb(&e, &p, 50, 50).0));
    assert!((95..=97).contains(&rgb(&e, &p, 12, 50).0));
    assert_eq!(eval(&mut e, &mut p, "['fill-opacity','stroke-opacity','stop-opacity','flood-opacity'].every(k=>{
        s.setProperty(k,'calc(20% + 15%)');
        if(val(k)!=='0.35'||CSS.supports(k,'calc(10px + 1px)'))return false;
        s.setProperty(k,'calc(3px)');if(val(k)!=='0.35')return false;
        s.setProperty(k,'min(2, 1.5)');if(val(k)!=='1')return false;
        s.setProperty(k,'calc(10% - 25%)');return val(k)==='0';
    })"), "true");
    assert_eq!(rgb(&e, &p, 50, 50), (255, 255, 255));
    assert_eq!(rgb(&e, &p, 12, 50), (255, 255, 255));
}

#[test]
fn svg_opacity_keyframes_interpolate_math_values_and_restore_on_cancel() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="100" height="100"><rect id="box" x="10" y="10" width="80" height="80"
            fill-opacity="0" stroke-opacity="0" stroke="black" stroke-width="10"/></svg>"#));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box'),
        a=b.animate([{fillOpacity:'calc(10% + 10%)',strokeOpacity:'calc(0.1 * 2)'},
                     {fillOpacity:'calc(100% - 20%)',strokeOpacity:'calc( 1 - 0.2)'}],1000);
        a.pause();a.currentTime=500;
        var c=getComputedStyle(b);[c.fillOpacity,c.strokeOpacity].join('/')"), "0.5/0.5");
    e.present(&mut p);
    for x in [7, 50] {
        assert!((127..=128).contains(&rgb(&e, &p, x, 50).0));
    }
    eval(&mut e, &mut p, "a.cancel()");
    e.tick(&mut p);
    e.present(&mut p);
    for x in [7, 50] {
        assert_eq!(rgb(&e, &p, x, 50), (255, 255, 255));
    }
}

#[test]
fn opacity_percentages_distinguish_typed_writes_from_css_text() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>#box{{fill-opacity:50%}}</style><div id=box></div>"));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box'), rule=document.styleSheets[1].cssRules[0];
        var props=['opacity','fill-opacity','stroke-opacity','stop-opacity','flood-opacity'];
        function exercise(s,map) {
            for(let k of props) {
                s.setProperty(k,'50%');
                if(s.getPropertyValue(k)!=='0.5' || map.get(k).unit!=='number')return 'text '+k;
                if(String(CSSStyleValue.parse(k,'50%'))!=='0.5')return 'parse '+k;
                s.setProperty(k,'2 3'); s.setProperty(k,'1.');
                if(s.getPropertyValue(k)!=='0.5')return 'invalid '+k;
                map.set(k,CSS.percent(50));
                if(s.getPropertyValue(k)!=='50%'||map.get(k).unit!=='percent'||map.get(k).value!==50)return 'typed '+k;
                s.color='red';
                if(s.getPropertyValue(k)!=='50%')return 'color '+k;
                map.set(k,'70%');
                if(map.get(k).unit!=='number'||s.getPropertyValue(k)!=='0.7')return 'set string '+k;
                map.set(k,CSS.percent(50));
            }
            return 'ok';
        }
        exercise(b.style,b.attributeStyleMap)"), "ok");
    assert_eq!(eval(&mut e, &mut p, "props.every(k=>b.computedStyleMap().get(k).unit==='number'&&
        b.computedStyleMap().get(k).value===0.5&&getComputedStyle(b).getPropertyValue(k)==='0.5')"), "true");
    assert_eq!(eval(&mut e, &mut p, "rule.cssText.includes('fill-opacity: 0.5;')"), "true");
    assert_eq!(eval(&mut e, &mut p, "rule.style.fillOpacity"), "0.5");
    assert_eq!(eval(&mut e, &mut p, "exercise(rule.style,rule.styleMap)"), "ok");
}

#[test]
fn typed_percentage_units_follow_copies_adoption_and_attribute_replacement() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<section id=wrap><div id=box></div></section>"));
    assert_eq!(eval(&mut e, &mut p, "var b=document.getElementById('box'),wrap=b.parentNode,
        other=document.implementation.createHTMLDocument(''), m=b.attributeStyleMap,
        read=el=>[el.style.opacity,el.style.fillOpacity].join('/');
        m.set('opacity',CSS.percent(50));m.set('fill-opacity',CSS.percent(70));
        var s=b.getAttribute('style');
        read(b)+' '+read(b.cloneNode(false))+' '+read(wrap.cloneNode(true).firstChild)
            +' '+read(other.importNode(wrap,true).firstChild)"), "50%/70% 50%/70% 50%/70% 50%/70%");
    assert_eq!(eval(&mut e, &mut p, "other.adoptNode(wrap);var away=read(b);
        document.body.appendChild(wrap);away+' '+read(b)"), "50%/70% 50%/70%");
    assert_eq!(eval(&mut e, &mut p, "b.setAttribute('style',s);read(b)"), "50%/70%");
    assert_eq!(eval(&mut e, &mut p, "b.style.opacity='50%';read(b)"), "0.5/70%");
    assert_eq!(eval(&mut e, &mut p, "b.setAttribute('style',s+' ');read(b)"), "0.5/0.7");
    assert_eq!(eval(&mut e, &mut p, "m.set('opacity',CSS.percent(50));m.set('fill-opacity',CSS.percent(70));
        b.style.cssText=b.style.cssText;read(b)"), "0.5/0.7");
    assert_eq!(eval(&mut e, &mut p, "m.set('opacity',CSS.percent(50));m.delete('opacity');b.style.opacity"), "");
    assert_eq!(eval(&mut e, &mut p, "m.set('opacity',CSS.percent(50));b.removeAttribute('style');
        b.setAttribute('style',s);read(b)"), "0.5/0.7");
}

#[test]
fn typed_percentage_units_are_ready_during_attribute_reactions() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<x-box id=box></x-box>"));
    assert_eq!(eval(&mut e,&mut p,"var seen=[];
        customElements.define('x-box',class extends HTMLElement {
            static get observedAttributes(){return ['style']}
            attributeChangedCallback() {
                seen.push(this.style.fillOpacity);
                if(seen.length===1)this.style.fillOpacity='40%';
            }
        });
        var b=document.getElementById('box');b.attributeStyleMap.set('fill-opacity',CSS.percent(60));
        seen.join('/')+' '+b.style.fillOpacity"),"60%/0.4 0.4");
}

#[test]
fn svg_text_line_breaks_react_to_cascade_changes_in_paint_and_hit_testing() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>.lines {{white-space:pre-line;line-height:60px}}</style>
        <svg width="300" height="160"><text id="line" x="10" y="40" class="lines" font-size="32">Ab
            Cd</text></svg>"#));
    let image = e.snapshot(&p);
    let hit = "document.elementFromPoint(16, 90).id";
    assert_eq!(eval(&mut e, &mut p, hit), "line");
    eval(&mut e, &mut p, "var el = document.getElementById('line'); el.removeAttribute('class')");
    assert_ne!(eval(&mut e, &mut p, hit), "line");
    assert!(image.rgba != e.snapshot(&p).rgba);
    eval(&mut e, &mut p, "el.style.whiteSpace='pre-line'; el.style.lineHeight='60px'");
    assert_eq!(eval(&mut e, &mut p, hit), "line");
    assert!(image.rgba == e.snapshot(&p).rgba);
    assert_eq!(eval(&mut e, &mut p, "el.textContent.includes('\\n')"), "true");
}

#[test]
fn svg_text_position_lists_hit_the_correct_refreshed_span() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="360" height="160"><text id="line" x="10 110 210" y="40 100 80" font-size="32">A<tspan id="span">BC</tspan></text></svg>"#));
    let hit = "document.elementFromPoint(115, 90).id";
    assert_eq!(eval(&mut e, &mut p, hit), "span");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(215, 72).id"), "span");
    eval(&mut e, &mut p, "document.getElementById('line').setAttribute('x', '10 160 260')");
    assert_ne!(eval(&mut e, &mut p, hit), "span");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(165, 90).id"), "span");
}

#[test]
fn text_length_mutations_update_svg_paint_and_hit_geometry() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="300" height="100"><text id="line" x="20" y="60"
            font-size="40" textLength="180" lengthAdjust="spacingAndGlyphs">XX</text></svg>"#));
    let hit = "document.elementFromPoint(170, 45).id";
    let expanded = e.snapshot(&p);
    assert_eq!(eval(&mut e, &mut p, hit), "line");
    eval(&mut e, &mut p, "var el = document.getElementById('line'); el.setAttribute('textLength', '20')");
    assert_ne!(eval(&mut e, &mut p, hit), "line");
    assert!(expanded.rgba != e.snapshot(&p).rgba);
    eval(&mut e, &mut p, "el.setAttribute('textLength', '180')");
    assert_eq!(eval(&mut e, &mut p, hit), "line");
    assert!(expanded.rgba == e.snapshot(&p).rgba);
}

#[test]
fn svg_vertical_text_tracks_the_page_writing_mode_and_hit_transform() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>.vertical {{ writing-mode:vertical-lr }}</style>
        <svg width="240" height="200"><g class="vertical"><text id="line" x="50" y="20"
            font-size="30" textLength="140" lengthAdjust="spacingAndGlyphs">XY</text></g></svg>"#));
    let hit = "document.elementFromPoint(50, 130).id";
    let vertical = e.snapshot(&p);
    assert_eq!(eval(&mut e, &mut p, hit), "line");
    eval(&mut e, &mut p, "var el = document.getElementById('line'); el.style.writingMode = 'horizontal-tb'");
    assert_ne!(eval(&mut e, &mut p, hit), "line");
    assert!(vertical.rgba != e.snapshot(&p).rgba);
    eval(&mut e, &mut p, "el.style.removeProperty('writing-mode')");
    assert_eq!(eval(&mut e, &mut p, hit), "line");
    assert!(vertical.rgba == e.snapshot(&p).rgba);
}

#[test]
fn svg_text_metrics_follow_positioned_glyphs_and_keep_span_indices_local() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="320" height="120"><g font-size="32">
          <text id="line" x="85 185 285" y="60" text-anchor="end" textLength="150"
              lengthAdjust="spacingAndGlyphs">X<tspan id="part">XX</tspan></text>
        </g></svg>"#));
    let before = eval(&mut e, &mut p, r#"var t = document.getElementById("line"), s = document.getElementById("part");
        function details(el, i) {
          const box = el.getBBox();
          return [el.getNumberOfChars(), el.getComputedTextLength(), el.getSubStringLength(i, 1),
              el.getStartPositionOfChar(i).x, el.getEndPositionOfChar(i).x, el.getExtentOfChar(i).width,
              box.x, box.width, el.getCharNumAtPosition({x:170,y:56}), el.getCharNumAtPosition({x:120,y:56})]
              .map(Math.round).join(",");
        }
        details(t, 1)"#);
    assert_eq!(before, "3,150,50,135,185,50,35,250,1,-1");
    assert_eq!(eval(&mut e, &mut p, "details(s, 0)"), "2,100,50,135,185,50,135,150,0,-1");
    assert_eq!(eval(&mut e, &mut p, "t.setAttribute('textLength', '90'); details(t, 1)"), "3,90,30,155,185,30,55,230,1,-1");
    assert_eq!(eval(&mut e, &mut p, "try {s.getExtentOfChar(2)} catch(e) {e.name}"), "IndexSizeError");
}

#[test]
fn svg_text_metrics_use_vertical_axes_without_adding_alignment_or_zoom_to_positions() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="200" height="180"><text id="line" x="75" y="20" font-size="30"
            style="writing-mode:vertical-rl;zoom:2" textLength="100" lengthAdjust="spacingAndGlyphs">XX</text></svg>"#));
    let positions = eval(&mut e, &mut p, r#"var t = document.getElementById('line');
        function positions() {
          const start = t.getStartPositionOfChar(0), end = t.getEndPositionOfChar(1);
          return [start.x, start.y, end.x, end.y, t.getExtentOfChar(0).height,
              t.getBBox().height, t.getCharNumAtPosition({x:75,y:90})].map(Math.round).join(',');
        }
        positions()"#);
    assert_eq!(positions, "75,20,75,120,50,100,1");
    assert_eq!(eval(&mut e, &mut p, "t.setAttribute('dominant-baseline', 'middle'); positions()"), positions);
    assert_eq!(eval(&mut e, &mut p, "t.style.writingMode='sideways-lr'; t.setAttribute('y','150'); positions()"),
        "75,150,75,50,50,100,1");
}

#[test]
fn svg_text_metrics_refresh_after_styles_and_viewport_changes_before_paint() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg id="root" width="200" height="100"><text id="line" x="50%" y="25"
            style="white-space:pre-line;line-height:50px">A
            <tspan id="part">B</tspan></text></svg>"#));
    let before = eval(&mut e, &mut p, r#"var t = document.getElementById('line'), s = document.getElementById('part');
        function pos() {
          const a = t.getStartPositionOfChar(0), b = s.getStartPositionOfChar(0);
          return [a.x, a.y, b.x, b.y].map(Math.round).join(',');
        }
        pos()"#);
    assert_eq!(before, "100,25,100,75");
    assert_eq!(eval(&mut e, &mut p, "document.getElementById('root').setAttribute('width','300'); pos()"), "150,25,150,75");
    assert_eq!(eval(&mut e, &mut p, "t.style.lineHeight='35px'; pos()"), "150,25,150,60");
    assert_eq!(eval(&mut e, &mut p, "var w = s.getComputedTextLength(); s.style.fontSize='48px'; s.getComputedTextLength() > w * 2"), "true");
}

#[test]
fn svg_text_metrics_in_skipped_content_agree_with_the_visible_ones() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}<style>.hidden {{ content-visibility: hidden }}</style>
        <div id="box" class="hidden" style="width:100px;height:100px"></div>"#));
    // The kerned pairs make a sum of single characters measurably wider.
    let measured = eval(&mut e, &mut p, r#"var box = document.getElementById('box');
        box.innerHTML = '<svg viewBox="0 0 100 100" xmlns="http://www.w3.org/2000/svg"><text id="t" x="10" y="10" style="font:10px sans-serif">AVAVAV To Ty</text></svg>';
        var t = document.getElementById('t');
        var forced = [t.getComputedTextLength(), t.getSubStringLength(0, 6), t.getBBox().width];
        box.classList.remove('hidden');
        var shown = [t.getComputedTextLength(), t.getSubStringLength(0, 6), t.getBBox().width];
        forced.join(',') + '|' + shown.join(',')"#);
    let (forced, shown) = measured.split_once('|').unwrap();
    assert_eq!(forced, shown);
}

#[test]
fn svg_text_metrics_preserve_cluster_boundaries_and_use_rendered_characters() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="240" height="100">
          <text id="line" x="20" y="60" style="font-size:30px">  A😀<tspan id="last">X</tspan>   </text>
        </svg>"#));
    let before = eval(&mut e, &mut p, r#"var t = document.getElementById('line'), last = document.getElementById('last');
        const a = t.getExtentOfChar(1), b = t.getExtentOfChar(2);
        [t.getNumberOfChars(), a.width > 0, a.x === b.x, a.width === b.width,
         t.getCharNumAtPosition({x:a.x + a.width / 2, y:58}),
         t.getSubStringLength(1,2) === t.getSubStringLength(1,1),
         t.getSubStringLength(3,0), t.getSubStringLength(3,99) === last.getComputedTextLength()].join(',')"#);
    assert_eq!(before, "4,true,true,true,1,true,0,true");
    assert_eq!(eval(&mut e, &mut p, "last.style.visibility='hidden'; t.getNumberOfChars()"), "4");
    assert_eq!(eval(&mut e, &mut p, "last.style.display='none'; t.getNumberOfChars()"), "3");
}

#[test]
fn svg_text_ranges_follow_the_selected_cells_and_viewbox() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="300" height="140" viewBox="0 0 150 70">
          <text id="line" x="10 90" y="50" textLength="40" lengthAdjust="spacingAndGlyphs">XX</text>
        </svg>"#));
    let selection = eval(&mut e, &mut p, r#"var t = document.getElementById('line'), r = document.createRange();
        r.setStart(t.firstChild, 1); r.setEnd(t.firstChild, 2);
        function box() {
          const b = r.getBoundingClientRect();
          return [b.x, b.width].map(Math.round).join(',');
        }
        box()"#);
    assert_eq!(selection, "180,40");
    assert_eq!(eval(&mut e, &mut p, "t.setAttribute('x','25 75'); box()"), "150,40");
}

#[test]
fn svg_spacing_changes_positions_and_extents_without_stretching_the_glyphs() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="220" height="220"><text id="line" x="20" y="30" font-size="20"
            textLength="180">X<tspan id="part">XX</tspan>X</text></svg>"#));
    let initial = eval(&mut e, &mut p, r#"var t = document.getElementById('line'), s = document.getElementById('part');
        function spacing(axis, base) {
          const start = i => t.getStartPositionOfChar(i)[axis], end = i => t.getEndPositionOfChar(i)[axis];
          const w = t.getSubStringLength(0, 1), d = (180 - w) / 3;
          const same = (a,b) => Math.abs(a-b) < .001;
          const hit = v => t.getCharNumAtPosition(axis === 'x' ? {x:v, y:28} : {x:20, y:v});
          return [same(start(0),base), same(start(1),base+d), same(end(3),base+180),
              same(s.getStartPositionOfChar(0)[axis],start(1)), same(s.getComputedTextLength(),2*w),
              same(t.getComputedTextLength(),4*w), same(t.getBBox()[axis === 'x' ? 'width' : 'height'],180),
              hit(base+d+w/2), hit(base+(d+w)/2)].join(',');
        }
        spacing('x', 20)"#);
    assert_eq!(initial, "true,true,true,true,true,true,true,1,-1");
    assert_eq!(eval(&mut e, &mut p, "t.style.writingMode = 'vertical-rl'; spacing('y', 30)"), initial);
    assert_eq!(eval(&mut e, &mut p, "t.setAttribute('lengthAdjust','spacingAndGlyphs'); Math.round(t.getComputedTextLength())"), "180");
    assert_eq!(eval(&mut e, &mut p, "t.removeAttribute('lengthAdjust'); t.setAttribute('textLength','35'); Math.round(t.getEndPositionOfChar(3).y)"), "65");
}

#[test]
fn svg_image_auto_geometry_matches_the_painted_size_and_updates_before_paint() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg id="root" width="240" height="90">
          <image id="art" x="10" y="10" width="120" height="30" style="width:auto"
               href="data:image/svg+xml,%3Csvg width='80' height='40'%3E%3Crect width='80' height='40' fill='lime'/%3E%3C/svg%3E"/>
        </svg>"#));
    let before = eval(&mut e, &mut p, r#"var art = document.getElementById('art');
        function size() {
            const b = art.getBBox();
            return [b.x, b.y, b.width, b.height].join(',');
        }
        size()"#);
    assert_eq!(before, "10,10,60,30");
    assert_eq!(rgb(&e, &p, 14, 24), (0, 255, 0));
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(75,24).id"), "root");
    assert_eq!(eval(&mut e, &mut p, "art.setAttribute('href', art.getAttribute('href').replaceAll('80','40')); size()"), "10,10,30,30");
    e.present(&mut p);
    assert_eq!(rgb(&e, &p, 14, 24), (0, 255, 0));
    assert_ne!(rgb(&e, &p, 53, 24), (0, 255, 0));
    assert_eq!(eval(&mut e, &mut p, "art.style.cssText='height:auto;width:25%'; size()"), "10,10,60,60");
    assert_eq!(eval(&mut e, &mut p, "art.style.width='auto'; size()"), "10,10,40,40");
}

#[test]
fn svg_image_dimensions_are_queryable_in_a_zero_height_viewport() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg height="0"><image id="art" width="70" height="80" style="width:auto;height:auto"
            xlink:href="data:image/svg+xml,%3Csvg width='200' viewBox='0 0 400 100'/%3E"/></svg>"#));
    let before = eval(&mut e, &mut p, r#"var art = document.getElementById('art');
        function size() {
            const b = art.getBBox();
            return [b.width, b.height].join(',');
        }
        size()"#);
    assert_eq!(before, "200,50");
    assert_eq!(eval(&mut e, &mut p, "art.style.height='30px'; size()"), "120,30");
    assert_eq!(eval(&mut e, &mut p, "art.setAttribute('href','data:image/svg+xml,%3Csvg/%3E'); size()"), "300,30");
}

#[test]
fn svg_image_auto_size_reads_raster_dimensions_even_without_a_viewport_raster() {
    let png = rabbithole_engine::gfx::Image::new(4, 2, vec![255; 32]).to_png();
    let data: String = png.iter().map(|b| format!("%{b:02X}")).collect();
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="200" height="60">
          <image height="20" href="data:image/png,{data}"/>
        </svg><svg height="0">
          <image height="20" href="data:image/png,{data}"/>
          <image width="10" height="20" style="width:auto;height:auto" href="data:image/png,{data}"/>
        </svg>"#));
    assert_eq!(eval(&mut e, &mut p, r#"Array.from(document.querySelectorAll('image'), im => {
        const box = im.getBBox();
        return [box.width, box.height].join('x');
    }).join(',')"#), "40x20,40x20,4x2");
}

#[test]
fn svg_image_without_an_intrinsic_ratio_fills_its_concrete_rectangle() {
    let mut e = engine();
    let p = load(&mut e, &format!(r#"{STYLE}
        <svg width="120" height="160">
          <image width="50" href="data:image/svg+xml,%3Csvg%3E%3Crect width='100%25' height='100%25' fill='lime'/%3E%3C/svg%3E"/>
        </svg>"#));
    for (x, y) in [(25, 10), (25, 75), (25, 140)] {
        assert_eq!(rgb(&e, &p, x, y), (0, 255, 0));
    }
    assert_ne!(rgb(&e, &p, 60, 75), (0, 255, 0));
}

#[test]
fn svg_image_without_a_ratio_keeps_absolute_units_in_the_requested_viewport() {
    let mut e = engine();
    let p = load(&mut e, &format!(r#"{STYLE}
        <svg width="200" height="130">
          <image width="50" height="100"
            href="data:image/svg+xml,%3Csvg%3E%3Crect width='40' height='20' fill='lime'/%3E%3C/svg%3E"/>
          <image x="70" width="100" height="50"
            href="data:image/svg+xml,%3Csvg width='100'%3E%3Crect width='40' height='20' fill='lime'/%3E%3C/svg%3E"/>
        </svg>"#));
    for left in [0, 70] {
        assert_eq!(rgb(&e, &p, left + 37, 17), (0, 255, 0));
        assert_ne!(rgb(&e, &p, left + 42, 17), (0, 255, 0));
        assert_ne!(rgb(&e, &p, left + 3, 25), (0, 255, 0));
    }
}

#[test]
fn svg_paint_order_keeps_sequence_identity_after_cssom_minimization() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<style>#box{{paint-order:markers fill stroke}}</style><div id=box></div>"));
    assert_eq!(eval(&mut e, &mut p, r#"var box=document.getElementById('box'), rule=document.styleSheets[1].cssRules[0];
        var key='paint-order', attr=box.attributeStyleMap, computed=box.computedStyleMap();
        function describe(v) { return v.constructor.name + ':' + v; }
        function check(s, map) {
            for (const [source,css] of [['fill stroke','fill'],['fill markers stroke','fill markers'],
                    ['markers fill stroke','markers'],['stroke fill','stroke'],['STROKE','stroke']]) {
                const expected='CSSStyleValue:'+css;
                const parsed=CSSStyleValue.parse(key,source);
                if (describe(parsed)!==expected) return 'parse '+describe(parsed);
                s.paintOrder=source;
                if (s.paintOrder!==css || describe(map.get(key))!==expected) return 'text '+describe(map.get(key));
                if (map===attr && describe(computed.get(key))!==expected) return 'computed '+describe(computed.get(key));
                map.set(key,parsed);
                if (describe(map.getAll(key)[0])!==expected) return 'roundtrip '+source;
                try { map.set('stroke',parsed); return 'wrong property'; } catch (e) { if(!(e instanceof TypeError)) throw e; }
            }
            for (const keyword of ['fill','stroke','markers']) {
                map.set(key,new CSSKeywordValue(keyword));
                s.color='teal';
                s.paintOrder='stroke normal';
                const expected='CSSKeywordValue:'+keyword;
                if (describe(map.get(key))!==expected) return 'keyword '+keyword;
                if (map===attr && describe(computed.get(key))!==expected) return 'computed keyword '+keyword;
                s.paintOrder=keyword;
                if (describe(map.get(key))!=='CSSStyleValue:'+keyword) return 'reset '+keyword;
                map.set(key,new CSSKeywordValue(keyword));
                s.cssText=s.cssText;
                if (describe(map.get(key))!=='CSSStyleValue:'+keyword) return 'cssText '+keyword;
                map.delete(key);
                if (map.has(key)) return 'delete '+keyword;
            }
            s.paintOrder='normal';
            for (const invalid of ['fill stroke','var(--order)']) {
                try { map.set(key,new CSSKeywordValue(invalid));return 'accepted '+invalid; }
                catch (e) { if (!(e instanceof TypeError)) throw e; }
            }
            if (describe(map.get(key))!=='CSSKeywordValue:normal') return 'normal';
            s.paintOrder='var(--my-order)';
            if (!(map.get(key) instanceof CSSUnparsedValue)) return 'variable';
            map.set(key,'inherit');
            return describe(map.get(key));
        }
        check(box.style,attr)"#), "CSSKeywordValue:inherit");
    assert_eq!(eval(&mut e, &mut p, "check(rule.style,rule.styleMap)"), "CSSKeywordValue:inherit");
    assert_eq!(eval(&mut e, &mut p, "attr.set(key,new CSSKeywordValue('stroke'));
        rule.style.setProperty(key,'fill','important');describe(computed.get(key))"), "CSSStyleValue:fill");
    assert_eq!(eval(&mut e, &mut p, "rule.style.removeProperty(key);describe(computed.get(key))"), "CSSKeywordValue:stroke");
}

#[test]
fn typed_paint_order_survives_copy_and_adoption_but_not_text_replacement() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("{STYLE}<div id=wrap><div id=box></div></div>"));
    assert_eq!(eval(&mut e, &mut p, r#"var box=document.getElementById('box'), wrap=box.parentNode,
        other=document.implementation.createHTMLDocument(''), map=box.attributeStyleMap, key='paint-order',
        typed=b=>b.attributeStyleMap.get(key) instanceof CSSKeywordValue;
        map.set('opacity',CSS.percent(75));map.set(key,new CSSKeywordValue('fill'));
        const original=box.getAttribute('style');
        var shallow=box.cloneNode(false), deep=wrap.cloneNode(true).firstChild, copy=other.importNode(wrap,true).firstChild;
        other.adoptNode(wrap);
        const first=typed(box);
        document.body.appendChild(wrap);
        box.setAttribute('style',original);
        [first,map===box.attributeStyleMap,typed(box),typed(shallow),typed(deep),typed(copy)].join(',')"#), "true,true,true,true,true,true");
    assert_eq!(eval(&mut e, &mut p, "box.style.opacity='75%';typed(box)+'/'+box.style.opacity"), "true/0.75");
    assert_eq!(eval(&mut e, &mut p, "map.set('opacity',CSS.percent(75));map.set(key,'fill');
        typed(box)+'/'+box.style.opacity"), "false/75%");
    assert_eq!(eval(&mut e, &mut p, "box.setAttribute('style',original+' ');
        [typed(box),box.style.opacity,typed(copy)].join('/')"), "false/0.75/true");
    assert_eq!(eval(&mut e, &mut p, "map.set(key,new CSSKeywordValue('stroke'));
        box.removeAttribute('style');box.style.paintOrder='stroke';typed(box)"), "false");
}

fn svg_ink_counts(e: &Engine, p: &Page, xs: std::ops::Range<u32>) -> [usize; 3] {
    let image = e.snapshot(p);
    let mut counts = [0; 3];
    for y in 0..100 {
        for x in xs.clone() {
            let at = ((y * image.width + x) * 4) as usize;
            let rgb = &image.rgba[at..at + 3];
            for i in 0..3 {
                if rgb[i] > 170 && rgb[(i + 1) % 3] < 60 && rgb[(i + 2) % 3] < 60 {
                    counts[i] += 1;
                }
            }
        }
    }
    counts
}

#[test]
fn svg_text_selection_changes_only_the_requested_ink_and_invalidates_one_raster() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>::selection{{background-color:transparent;stroke:lime}}</style>
        <div><svg width="200" height="90">
          <text x="20" y="65" font-size="55" fill="blue" stroke="red" stroke-width="2">MW</text>
        </svg><svg width="100" height="90"><rect width="100" height="90"/></svg></div>"#));
    e.present(&mut p);
    let before = e.snapshot(&p);
    let colors = svg_ink_counts(&e, &p, 0..200);
    assert!(colors[0] > 50 && colors[1] == 0 && colors[2] > 50, "{colors:?}");
    let count = p.incr.svg_rasters;
    eval(&mut e, &mut p, "var sel=getSelection(), r=document.createRange();
        r.selectNodeContents(document.querySelector('div'));sel.addRange(r)");
    e.present(&mut p);
    let selected = svg_ink_counts(&e, &p, 0..200);
    assert!(selected[0] == 0 && selected[1] > 50 && selected[2] > 50, "{selected:?}");
    assert_eq!(p.incr.svg_rasters, count + 1);
    e.rebuild_display_list(&mut p);
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, count + 1);
    eval(&mut e, &mut p, "sel.removeAllRanges()");
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, count + 2);
    assert!(e.snapshot(&p).rgba == before.rgba);
}

#[test]
fn svg_text_selection_tracks_partial_ranges_and_moving_between_spans() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>
          ::selection{{background-color:transparent;fill:lime}}
          tspan::selection{{color:blue;fill:currentColor}}
        </style>
        <svg width="320" height="100"><text id="t" x="20" y="65" font-size="48"
          fill="red">MM<tspan x="190">M</tspan></text></svg>"#));
    let geometry = eval(&mut e, &mut p, "var t=document.getElementById('t'), sel=getSelection();
        function select(n,start,end) {
            var r=document.createRange();r.setStart(n,start);r.setEnd(n,end);
            sel.removeAllRanges();sel.addRange(r);
        }
        function width() { return t.getBBox().width; }
        width()");
    eval(&mut e, &mut p, "select(t.firstChild,1,2)");
    e.present(&mut p);
    let middle = svg_ink_counts(&e, &p, 0..170);
    assert!(middle[0] > 50 && middle[1] > 50 && middle[2] == 0, "{middle:?}");
    assert_eq!(eval(&mut e, &mut p, "width()"), geometry);
    eval(&mut e, &mut p, "select(t.lastChild.firstChild,0,1)");
    e.present(&mut p);
    assert_eq!(svg_ink_counts(&e, &p, 0..170)[1], 0);
    let last = svg_ink_counts(&e, &p, 170..300);
    assert!(last[0] == 0 && last[1] == 0 && last[2] > 50, "{last:?}");
    eval(&mut e, &mut p, "t.setAttribute('x','20 100');select(t.firstChild,1,2)");
    e.present(&mut p);
    let partial = svg_ink_counts(&e, &p, 95..170);
    assert!(partial[0] == 0 && partial[1] > 50, "{partial:?}");
    assert!(svg_ink_counts(&e, &p, 0..90)[0] > 50);
    assert!(svg_ink_counts(&e, &p, 170..300)[0] > 50);
}

#[test]
fn svg_text_selection_reshades_the_middle_character_after_a_rule_change() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style id="rules">text::selection{{background-color:transparent;fill:none}}</style>
        <svg width="200" height="100">
          <text id="line" x="15" y="65" font-size="48" fill="red">MMM</text>
        </svg>"#));
    e.present(&mut p);
    let initial = e.snapshot(&p);
    let middle = eval(&mut e, &mut p, "var t=document.getElementById('line'),
        start=i=>Math.round(t.getStartPositionOfChar(i).x);
        [start(1),start(2)].join(',')");
    let (left, right) = middle.split_once(',').unwrap();
    let span = left.parse::<u32>().unwrap() + 2..right.parse::<u32>().unwrap() - 2;
    assert!(svg_ink_counts(&e, &p, span.clone())[0] > 50);
    eval(&mut e, &mut p, "var r=document.createRange(),sel=getSelection();
        r.setStart(t.firstChild,1);r.setEnd(t.firstChild,2);sel.addRange(r)");
    e.present(&mut p);
    assert_eq!(svg_ink_counts(&e, &p, span.clone()), [0; 3]);
    assert!(svg_ink_counts(&e, &p, 0..span.start)[0] > 50);
    assert!(svg_ink_counts(&e, &p, span.end..200)[0] > 50);
    eval(&mut e, &mut p, "document.getElementById('rules').textContent=
        'text::selection{background-color:transparent;fill:blue}'");
    e.present(&mut p);
    assert!(svg_ink_counts(&e, &p, span)[2] > 50);
    eval(&mut e, &mut p, "sel.removeAllRanges()");
    e.present(&mut p);
    assert!(e.snapshot(&p).rgba == initial.rgba);
}

#[test]
fn svg_text_selection_maps_expansions_and_reuses_the_pending_offscreen_raster() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>
          text {{text-transform:uppercase}}
          text::selection {{background-color:transparent; fill:lime}}
        </style>
        <svg width="230" height="90">
          <text id="line" x="15" y="65" font-size="48" fill="red">MßM</text>
        </svg>"#));
    e.present(&mut p);
    let initial = e.snapshot(&p);
    let count = p.incr.svg_rasters;
    p.incr.present_area = Some(rabbithole_engine::gfx::Rect::new(0.0, 900.0, 400.0, 300.0));
    let positions = eval(&mut e, &mut p, "var t=document.getElementById('line'),
        sel=getSelection(), r=document.createRange();
        r.setStart(t.firstChild,1);r.setEnd(t.firstChild,2);sel.addRange(r);
        [1,2,3].map(i=>Math.round(t.getStartPositionOfChar(i).x)).join(',')");
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, count);
    p.incr.present_area = None;
    e.present(&mut p);
    assert_eq!(p.incr.svg_rasters, count + 1);
    let positions: Vec<u32> = positions.split(',').map(|x| x.parse().unwrap()).collect();
    for pair in positions.windows(2) {
        let middle = svg_ink_counts(&e, &p, pair[0] + 1..pair[1] - 1);
        assert!(middle[0] == 0 && middle[1] > 30, "{middle:?}");
    }
    eval(&mut e, &mut p, "sel.removeAllRanges()");
    e.present(&mut p);
    assert!(e.snapshot(&p).rgba == initial.rgba);
}

#[test]
fn svg_text_path_moves_live_text_pixel_and_pointer_geometry_together() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r##"{STYLE}
        <svg width="350" height="175"><text font-size="32" fill="green">
            <textPath id="tp" href="#rail" startOffset="30">XYZ</textPath></text>
            <path id="rail" display="none" transform="translate(10 5)" d="M20 50h240" pathLength="120"/>
        </svg>"##));
    let before = e.snapshot(&p);
    let at = eval(&mut e, &mut p, r#"var rail = document.getElementById('rail'), tp = document.getElementById('tp');
        function position() {
          const a = tp.getStartPositionOfChar(0);
          return [a.x, a.y, tp.getRotationOfChar(0)].map(Math.round).join();
        }
        position()"#);
    assert_eq!(at, "90,55,0");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(96,48).id"), "tp");
    assert_eq!(eval(&mut e, &mut p, "rail.setAttribute('d','M20 120h240'); position()"), "90,125,0");
    assert_ne!(eval(&mut e, &mut p, "document.elementFromPoint(96,48).id"), "tp");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(96,118).id"), "tp");
    assert!(e.snapshot(&p).rgba != before.rgba);
    let restored = eval(&mut e, &mut p, "tp.setAttribute('path','M60 55h240 L'); position()");
    assert_eq!(restored, "90,55,0");
    assert!(e.snapshot(&p).rgba == before.rgba);
    assert_eq!(eval(&mut e, &mut p, "tp.setAttribute('path','bad'); position()"), "90,125,0");
    assert_eq!(eval(&mut e, &mut p, "rail.setAttribute('pathLength','0'); position()"), "0,0,0");
    assert_eq!(eval(&mut e, &mut p, "tp.setAttribute('startOffset','25%'); position()"), "90,125,0");
    assert_eq!(eval(&mut e, &mut p, "tp.setAttribute('path','M60 55'); position()"), "0,0,0");
}

#[test]
fn svg_text_path_places_whole_clusters_and_resumes_at_the_end() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="300" height="200"><text font-size="24" fill="green"><textPath id="tp"
            path="M50 40v100 M150 40v100" textLength="80" lengthAdjust="spacingAndGlyphs"
            text-anchor="middle" startOffset="75%"><tspan id="part">XX</tspan></textPath><tspan id="tail">Y</tspan></text></svg>"#));
    let before = e.snapshot(&p);
    let at = eval(&mut e, &mut p, r#"var s = document.getElementById('part'), t = document.getElementById('tail');
        function metrics() {
            const a = s.getStartPositionOfChar(0), b = s.getEndPositionOfChar(1);
            const c = t.getStartPositionOfChar(0), box = s.getBBox();
            return [a.x,a.y,b.x,b.y,s.getRotationOfChar(0),s.getComputedTextLength(),
                box.height,c.x,c.y,s.getCharNumAtPosition({x:155,y:110})].map(Math.round).join();
        }
        metrics()"#);
    assert_eq!(at, "150,50,150,130,90,80,80,150,140,1");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(155,110).id"), "part");
    assert_eq!(eval(&mut e, &mut p, "s.parentElement.setAttribute('side','right'); metrics()"),
        "50,130,50,50,-90,80,80,50,40,-1");
    assert_eq!(eval(&mut e, &mut p, "document.elementFromPoint(45,110).id"), "part");
    assert!(e.snapshot(&p).rgba != before.rgba);
}

#[test]
fn svg_text_path_curves_keep_selection_and_hidden_clusters_separate() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>text::selection {{ fill:blue; background:transparent }}</style>
        <svg width="300" height="180"><text font-size="34" fill="green"><textPath id="tp"
            path="M30 120 Q130 0 230 120" textLength="144" lengthAdjust="spacingAndGlyphs">XXX</textPath></text></svg>"#));
    let initial = e.snapshot(&p);
    let blues = |rgba: &[u8]| rgba.chunks_exact(4).enumerate()
        .filter(|(_, c)| c[2] > c[0] && c[2] > c[1]).map(|(i, _)| i % 400).collect::<Vec<_>>();
    assert!(blues(&initial.rgba).is_empty());
    assert_eq!(eval(&mut e, &mut p, r#"var tp = document.getElementById('tp');
        tp.getRotationOfChar(0) < -20 && tp.getRotationOfChar(2) > -10 &&
        tp.getStartPositionOfChar(0).y > tp.getStartPositionOfChar(2).y"#), "true");
    eval(&mut e, &mut p, r#"var selected = document.createRange();
        selected.setStart(tp.firstChild, 1); selected.setEnd(tp.firstChild, 2);
        getSelection().addRange(selected)"#);
    let selected = blues(&e.snapshot(&p).rgba);
    assert!(selected.len() > 30 && selected.iter().all(|&x| (44..130).contains(&x)));
    eval(&mut e, &mut p, "getSelection().removeAllRanges()");
    assert!(initial.rgba == e.snapshot(&p).rgba);
    eval(&mut e, &mut p, "tp.setAttribute('startOffset','120%')");
    assert!(e.snapshot(&p).rgba.chunks_exact(4).all(|c| c[0] == c[1] && c[1] == c[2]));
}

#[test]
fn svg_text_path_clips_and_hits_follow_the_same_rotated_outline() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg id="s" width="220" height="180"><clipPath id="c">
          <text font-size="52"><textPath id="tp" path="M25 80h160">X</textPath></text>
        </clipPath><rect id="r" width="220" height="180" clip-path="url(#c)" fill="red"/></svg>"#));
    let red = |e: &Engine, p: &Page| {
        let pixels = e.snapshot(p);
        let w = pixels.width as usize;
        let solid = |i: usize| pixels.rgba[4 * i..4 * i + 3] == [255, 0, 0];
        let i = (w..w * 179).find(|&i| solid(i) && solid(i - 1) && solid(i + 1) && solid(i - w) && solid(i + w))
            .expect("an interior point of the glyph");
        ((i % w) as u32, (i / w) as u32)
    };
    let (a, b) = red(&e, &p);
    assert!(a < 90 && b < 80);
    assert_svg_clip(&mut e, &mut p, &[(a, b, true)]);
    eval(&mut e, &mut p, "document.getElementById('tp').setAttribute('path','M130 60v100')");
    let (c, d) = red(&e, &p);
    assert!(c > 130 && d >= 60, "({a},{b}) -> ({c},{d})");
    assert_svg_clip(&mut e, &mut p, &[(c, d, true), (a, b, false)]);
}

#[test]
fn svg_text_edges_collapse_across_spans_and_comments_before_positioning() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="300" height="120"><text id="line" x="20" y="12" dx="3" dy="4"> <tspan> </tspan><textPath
            id="path" path="M50 50H260"> <!-- boundary --> AB  </textPath> </text></svg>"#));
    let before = eval(&mut e, &mut p, r#"var line = document.getElementById('line'), tp = document.getElementById('path');
        function details() {
            const a = tp.getStartPositionOfChar(0);
            return [line.getNumberOfChars(), tp.getNumberOfChars(), a.x, a.y].map(Math.round).join();
        }
        details()"#);
    assert_eq!(before, "2,2,73,54");
    assert_eq!(eval(&mut e, &mut p, "line.style.whiteSpace='pre'; details()"), "9,6,50,50");
    assert_eq!(eval(&mut e, &mut p, "line.style.whiteSpace='normal'; details()"), before);
}

#[test]
fn svg_text_edges_keep_the_first_bidi_control_at_the_start_of_the_shaped_run() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <svg width="300" height="100"><text font-size="24"> <textPath id="tp"
            path="M12 60H288"> <!-- start --> &#x202e;abc </textPath> </text></svg>"#));
    let initial = e.snapshot(&p);
    let pos = eval(&mut e, &mut p, r#"var tp = document.getElementById('tp');
        const x = i => tp.getStartPositionOfChar(i).x;
        [tp.getNumberOfChars(), x(0) === x(1), x(1) > x(2), x(2) > x(3)].join(',')"#);
    assert_eq!(pos, "4,true,true,true");
    eval(&mut e, &mut p, "tp.textContent='cba'");
    assert!(initial.rgba == e.snapshot(&p).rgba);
}

#[test]
fn svg_selection_width_alone_strokes_only_the_selected_text() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style id="rules">text::selection {{ stroke-width: 6px }}</style>
        <svg width="240" height="100">
          <text x="12" y="70" font-size="42" stroke="red" fill="none" stroke-width="0"><tspan id="part">MMM</tspan></text>
        </svg>"#));
    e.present(&mut p);
    let initial = e.snapshot(&p);
    assert_eq!(svg_ink_counts(&e, &p, 0..240), [0; 3]);
    let edges = eval(&mut e, &mut p, r#"var t = document.getElementById('part'), r = document.createRange();
        r.setStart(t.firstChild, 1); r.setEnd(t.firstChild, 2); getSelection().addRange(r);
        [1,2].map(i => Math.round(t.getStartPositionOfChar(i).x)).join(',')"#);
    let (a, b) = edges.split_once(',').unwrap();
    let (a, b) = (a.parse::<u32>().unwrap(), b.parse::<u32>().unwrap());
    e.present(&mut p);
    let selected = e.snapshot(&p);
    let wide = svg_ink_counts(&e, &p, a..b)[0];
    assert!(wide > 100);
    assert_eq!(svg_ink_counts(&e, &p, 0..a - 1), [0; 3]);
    assert_eq!(svg_ink_counts(&e, &p, b + 1..240), [0; 3]);
    eval(&mut e, &mut p, "var rules = document.getElementById('rules');
        rules.textContent = 'text::selection{stroke-width:6px} tspan::selection{stroke-width:initial}'");
    e.present(&mut p);
    let thin = svg_ink_counts(&e, &p, a..b)[0];
    assert!(thin > 0 && thin < wide);
    eval(&mut e, &mut p, "rules.textContent = 'text::selection{stroke-width:0}'");
    e.present(&mut p);
    assert!(e.snapshot(&p).rgba == initial.rgba);
    eval(&mut e, &mut p, "rules.textContent = 'text::selection{stroke-width:6px}'");
    e.present(&mut p);
    assert!(e.snapshot(&p).rgba == selected.rgba);
    eval(&mut e, &mut p, "getSelection().removeAllRanges()");
    e.present(&mut p);
    assert!(e.snapshot(&p).rgba == initial.rgba);
}

#[test]
fn svg_selection_width_resolves_the_viewport_and_follows_the_path() {
    let mut e = engine();
    let mut p = load(&mut e, &format!(r#"{STYLE}
        <style>text::selection {{ fill:blue; stroke:lime; stroke-width:calc(2% + 1px) }}</style>
        <svg width="200" height="200">
          <text id="t" opacity=".8" font-size="40" fill="red" stroke-width="0">
            <textPath id="tp" path="M12 130Q90 10 180 130">Wave</textPath>
          </text>
        </svg>"#));
    let before = e.snapshot(&p);
    eval(&mut e, &mut p, "var r = document.createRange();
        r.selectNodeContents(document.getElementById('tp')); getSelection().addRange(r)");
    e.present(&mut p);
    let selected = e.snapshot(&p);
    assert!(svg_ink_counts(&e, &p, 0..200)[1] > 100);
    eval(&mut e, &mut p, "getSelection().removeAllRanges()");
    e.present(&mut p);
    assert!(e.snapshot(&p).rgba == before.rgba);
    eval(&mut e, &mut p, "document.getElementById('t').style.cssText='fill:blue;stroke:lime;stroke-width:5px'");
    e.present(&mut p);
    assert!(e.snapshot(&p).rgba == selected.rgba);
}

#[test]
fn icons_follow_the_sprite_they_use_wherever_it_changes() {
    let mut e = engine();
    // The icon is drawn first; a script brings the sprite later.
    let mut p = load(&mut e, &format!("{STYLE}<svg id=icon width=100 height=100><use href='#i' /></svg><div id=holder></div>"));
    assert_eq!(rgb(&e, &p, 50, 50), (255, 255, 255));
    let sprite = "<svg style=\"display:none\"><symbol id=i viewBox=\"0 0 10 10\"><path id=p d=\"M0 0H10V10H0Z\" fill=\"red\" /></symbol></svg>";
    eval(&mut e, &mut p, &format!("document.getElementById('holder').innerHTML = '{sprite}'"));
    assert_eq!(rgb(&e, &p, 50, 50), (255, 0, 0));
    eval(&mut e, &mut p, "document.getElementById('p').setAttribute('fill', 'lime')");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 255, 0));
    // Its name goes to another drawing and comes back.
    eval(&mut e, &mut p, "document.getElementById('i').id = 'j'");
    assert_eq!(rgb(&e, &p, 50, 50), (255, 255, 255));
    eval(&mut e, &mut p, "document.getElementById('j').id = 'i'");
    assert_eq!(rgb(&e, &p, 50, 50), (0, 255, 0));
    eval(&mut e, &mut p, "document.getElementById('holder').firstChild.remove()");
    assert_eq!(rgb(&e, &p, 50, 50), (255, 255, 255));
    // As an XML document parsed and imported, as sprite loaders do.
    let xml = sprite.replace("<svg ", "<svg xmlns=\"http://www.w3.org/2000/svg\" ").replace("id=i", "id=\"i\"").replace("id=p", "id=\"p\"");
    eval(&mut e, &mut p, &format!("document.body.appendChild(document.importNode(new DOMParser().parseFromString('{xml}', 'image/svg+xml').documentElement, true))"));
    assert_eq!(rgb(&e, &p, 50, 50), (255, 0, 0));
}
