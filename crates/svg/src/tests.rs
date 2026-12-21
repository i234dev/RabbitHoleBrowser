//! Parsing and rendering tests.

use crate::SvgTree;
use rabbithole_gfx::{Canvas, Color, FontContext, Rect};

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M12 2L2 7l10 5 10-5-10-5zm0 13L2 10v7l10 5 10-5v-7l-10 5z" fill="#4285f4"/></svg>"##;

const LOGO: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 200 100">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0%" stop-color="red"/>
      <stop offset="100%" stop-color="blue"/>
    </linearGradient>
    <radialGradient id="r" cx="50%" cy="50%" r="50%">
      <stop offset="0" stop-color="#fff"/>
      <stop offset="1" stop-color="#000" stop-opacity="0.5"/>
    </radialGradient>
    <clipPath id="c"><circle cx="50" cy="50" r="30"/></clipPath>
  </defs>
  <rect x="10" y="10" width="80" height="80" fill="url(#g)" transform="rotate(10 50 50)"/>
  <g transform="translate(100,0)" opacity="0.8">
    <rect width="100" height="100" fill="url(#r)" clip-path="url(#c)"/>
  </g>
  <text x="100" y="95" text-anchor="middle" font-size="12" font-family="sans-serif" fill="#333">Logo</text>
</svg>"##;

const CHART: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="200">
  <style>
    .axis { stroke: #888; stroke-width: 1; }
    .series { fill: none; stroke: #e91e63; stroke-width: 2; stroke-linejoin: round; }
    text { font: 10px sans-serif; fill: #444; }
  </style>
  <line class="axis" x1="30" y1="170" x2="290" y2="170"/>
  <line class="axis" x1="30" y1="10" x2="30" y2="170"/>
  <polyline class="series" points="30,150 80,120 130,140 180,60 230,80 280,30"/>
  <polygon points="40,160 60,160 50,140" fill="#2196f3" stroke="black" stroke-dasharray="2 1"/>
  <text x="150" y="190" text-anchor="middle">Time</text>
  <ellipse cx="200" cy="100" rx="20" ry="10" fill="none" stroke="green"/>
</svg>"##;

const SPRITE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 100 100">
  <symbol id="dot" viewBox="0 0 10 10"><circle cx="5" cy="5" r="5"/></symbol>
  <use xlink:href="#dot" x="10" y="10" width="30" height="30" fill="green"/>
  <use href="#dot" x="60" y="60" width="30" height="30" fill="red"/>
  <g id="grp"><rect x="0" y="0" width="10" height="10" fill="orange"/></g>
  <use href="#grp" x="45" y="45"/>
  <use href="#nope"/>
</svg>"##;

fn fonts() -> FontContext {
    FontContext::new()
}

#[test]
fn parses_icon() {
    let t = SvgTree::parse(ICON).expect("icon parses");
    let (w, h, vb) = t.intrinsic_size();
    assert_eq!((w, h), (Some(24.0), Some(24.0)));
    let vb = vb.unwrap();
    assert_eq!((vb.x, vb.y, vb.w, vb.h), (0.0, 0.0, 24.0, 24.0));
    assert_eq!(t.resolve_size(None, None), (24.0, 24.0));
    assert_eq!(t.resolve_size(Some(48.0), None), (48.0, 48.0));
    assert!(t.node_count() >= 2);
}

#[test]
fn parses_logo_chart_sprite() {
    let logo = SvgTree::parse(LOGO).expect("logo parses");
    assert_eq!(logo.intrinsic_size().0, None);
    assert_eq!(logo.resolve_size(None, None), (300.0, 150.0));
    assert_eq!(logo.resolve_size(None, Some(50.0)), (100.0, 50.0));
    assert!(logo.node_count() >= 8, "{}", logo.node_count());
    let chart = SvgTree::parse(CHART).expect("chart parses");
    assert_eq!(chart.intrinsic_size(), (Some(300.0), Some(200.0), None));
    let sprite = SvgTree::parse(SPRITE).expect("sprite parses");
    assert!(sprite.node_count() >= 6);
}

#[test]
fn garbage_does_not_panic() {
    assert!(SvgTree::parse("hello").is_none());
    assert!(SvgTree::parse("<svg").is_some() || SvgTree::parse("<svg").is_none());
    let truncated = &LOGO[..LOGO.len() / 2];
    let _ = SvgTree::parse(truncated);
    let _ = SvgTree::parse("<svg viewBox='a b c d' width='-5'><path d='M 1e999 Q'/><circle r='x'/><use href='#self' id='self'/><rect width='1e40' height='1e40'/></svg>");
    let t = SvgTree::parse("<svg><g id='a'><use href='#b'/></g><g id='b'><use href='#a'/></g></svg>").unwrap();
    let f = fonts();
    let mut c = Canvas::new(20, 20);
    t.render(&mut c, &f, Rect::new(0.0, 0.0, 20.0, 20.0));
}

#[test]
fn preserve_aspect_ratio_placement() {
    // 100×50 viewBox into a 200×200 box, meet + centred: content spans y 50..150.
    let svg = r##"<svg viewBox="0 0 100 50"><rect width="100" height="50" fill="red"/></svg>"##;
    let t = SvgTree::parse(svg).unwrap();
    let img = t.rasterize(&fonts(), 200, 200);
    assert_eq!(img.pixel(100, 100)[3], 255);
    assert_eq!(img.pixel(100, 25)[3], 0, "above the content should be transparent");
    assert_eq!(img.pixel(100, 175)[3], 0);
    let p = img.pixel(100, 100);
    assert!(p[0] > 200 && p[1] < 50 && p[2] < 50, "{p:?}");
    let slice = r##"<svg viewBox="0 0 100 50" preserveAspectRatio="xMinYMin slice"><rect width="100" height="50" fill="red"/></svg>"##;
    let t = SvgTree::parse(slice).unwrap();
    let img = t.rasterize(&fonts(), 200, 200);
    assert_eq!(img.pixel(100, 25)[3], 255);
}

#[test]
fn renders_circle_with_transparency() {
    let svg = r##"<svg width="100" height="100"><circle cx="50" cy="50" r="40" fill="red"/></svg>"##;
    let t = SvgTree::parse(svg).unwrap();
    let img = t.rasterize(&fonts(), 100, 100);
    let center = img.pixel(50, 50);
    assert_eq!(center[3], 255);
    assert!(center[0] > 240 && center[1] < 20 && center[2] < 20, "{center:?}");
    assert_eq!(img.pixel(2, 2)[3], 0);
    assert_eq!(img.pixel(97, 97)[3], 0);
}

#[test]
fn renders_gradient_and_stroke() {
    let svg = r##"<svg width="100" height="20"><defs><linearGradient id="g"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs><rect width="100" height="20" fill="url(#g)"/></svg>"##;
    let t = SvgTree::parse(svg).unwrap();
    let img = t.rasterize(&fonts(), 100, 20);
    let left = img.pixel(1, 10);
    let right = img.pixel(98, 10);
    assert!(left[0] > 200 && left[2] < 60, "{left:?}");
    assert!(right[2] > 200 && right[0] < 60, "{right:?}");

    let svg = r##"<svg width="100" height="100"><rect x="10" y="10" width="80" height="80" fill="none" stroke="black" stroke-width="4"/></svg>"##;
    let t = SvgTree::parse(svg).unwrap();
    let img = t.rasterize(&fonts(), 100, 100);
    assert_eq!(img.pixel(50, 50)[3], 0, "interior must stay transparent");
    assert!(img.pixel(10, 50)[3] > 200, "stroke on the left edge");
}

#[test]
fn use_symbol_opacity_display_none() {
    let t = SvgTree::parse(SPRITE).unwrap();
    let img = t.rasterize(&fonts(), 100, 100);
    let p = img.pixel(25, 25);
    assert!(p[3] > 200 && p[1] > 100 && p[0] < 50, "green symbol instance: {p:?}");
    let p = img.pixel(75, 75);
    assert!(p[3] > 200 && p[0] > 200, "red symbol instance: {p:?}");
    let p = img.pixel(50, 50);
    assert!(p[3] > 200 && p[0] > 200 && p[1] > 100, "orange group use: {p:?}");

    let svg = r##"<svg width="10" height="10"><rect width="10" height="10" fill="black" opacity="0.5"/></svg>"##;
    let img = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 10, 10);
    let p = img.pixel(5, 5);
    assert!((100..=160).contains(&p[3]), "half opacity: {p:?}");

    let svg = r##"<svg width="10" height="10"><g display="none"><rect width="10" height="10" fill="black"/></g><g style="display:none"><rect width="10" height="10"/></g></svg>"##;
    let img = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 10, 10);
    assert_eq!(img.pixel(5, 5)[3], 0);
}

#[test]
fn class_styles_clip_and_text() {
    let t = SvgTree::parse(CHART).unwrap();
    let img = t.rasterize(&fonts(), 300, 200);
    // The blue triangle around (50, 155).
    let p = img.pixel(50, 155);
    assert!(p[3] > 200 && p[2] > 150, "{p:?}");
    // Text "Time" near (150, 185) produces some dark pixels.
    let mut dark = 0;
    for x in 120..180 {
        for y in 178..192 {
            let px = img.pixel(x, y);
            if px[3] > 100 {
                dark += 1;
            }
        }
    }
    assert!(dark > 10, "text pixels: {dark}");

    let logo = SvgTree::parse(LOGO).unwrap();
    let img = logo.rasterize(&fonts(), 200, 100);
    // Clipped radial: outside the circle (at 105, 5) is transparent, centre (150, 50) painted.
    assert_eq!(img.pixel(105, 5)[3], 0);
    assert!(img.pixel(150, 50)[3] > 100);
    // Rotated gradient rect painted around its centre.
    assert!(img.pixel(50, 50)[3] > 200);
}

#[test]
fn inline_from_dom_with_page_styles() {
    let doc = rabbithole_html::parse(r##"<p>hi <svg class="ic" viewBox="0 0 10 10" width="10" height="10"><path d="M0 0h10v10H0z"/></svg></p>"##);
    let root = doc.find_element("svg").unwrap();
    let t = SvgTree::from_dom(&doc, root, &|_, prop| if prop == "fill" { Some("rgb(0, 128, 0)".into()) } else { None }).unwrap();
    let img = t.rasterize(&fonts(), 10, 10);
    let p = img.pixel(5, 5);
    assert!(p[1] > 100 && p[0] < 30, "page css fill applied: {p:?}");
}

#[test]
fn render_into_canvas_region() {
    let t = SvgTree::parse(ICON).unwrap();
    let f = fonts();
    let mut c = Canvas::new(60, 60);
    c.clear(Color::WHITE);
    t.render(&mut c, &f, Rect::new(10.0, 10.0, 40.0, 40.0));
    // Outside the dest rect stays white.
    assert_eq!(c.data[0], 0xffffff);
    // Something blue was painted inside.
    let painted = c.data.iter().any(|&p| p != 0xffffff);
    assert!(painted);
}

#[test]
fn renders_many_icons_quickly() {
    let mut svg = String::from(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000">"##);
    for i in 0..500 {
        let x = (i % 25) * 40;
        let y = (i / 25) * 40;
        svg.push_str(&format!(
            r##"<g transform="translate({x} {y}) scale(1.5)"><path d="M12 2L2 7l10 5 10-5-10-5zm0 13L2 10v7l10 5 10-5v-7l-10 5z" fill="#4285f4" stroke="#123" stroke-width="0.5"/></g>"##
        ));
    }
    svg.push_str("</svg>");
    let t = SvgTree::parse(&svg).unwrap();
    assert!(t.node_count() >= 1000);
    let f = fonts();
    let mut c = Canvas::new(1000, 1000);
    let start = std::time::Instant::now();
    t.render(&mut c, &f, Rect::new(0.0, 0.0, 1000.0, 1000.0));
    let elapsed = start.elapsed();
    assert!(elapsed.as_millis() < 2000, "took {elapsed:?}");
}

#[test]
fn pattern_fills_tiles() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
      <defs>
        <pattern id="p" patternUnits="userSpaceOnUse" x="0" y="0" width="50" height="100">
          <rect x="0" y="0" width="25" height="50" fill="#00ff00"/>
          <rect x="25" y="0" width="25" height="50" fill="#ff00ff"/>
          <rect x="0" y="50" width="25" height="50" fill="#ffff00"/>
          <rect x="25" y="50" width="25" height="50" fill="#0000ff"/>
        </pattern>
      </defs>
      <rect width="50" height="100" fill="url(#p)" transform="matrix(2 0 0 1 0 0)"/>
    </svg>"##;
    let t = SvgTree::parse(svg).expect("parses");
    let fonts = FontContext::new();
    let img = t.rasterize(&fonts, 100, 100);
    let px = |x: usize, y: usize| {
        let i = (y * 100 + x) * 4;
        (img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3])
    };
    assert_eq!(px(25, 25), (0, 255, 0, 255));
    assert_eq!(px(75, 25), (255, 0, 255, 255));
    assert_eq!(px(25, 75), (255, 255, 0, 255));
    assert_eq!(px(75, 75), (0, 0, 255, 255));
    // Laid out at a CSS size, rasterized at twice that.
    let svg = svg.replace(r#"width="100" height="100""#, "");
    let t = SvgTree::parse_in(&svg, Some((100.0, 100.0))).expect("parses");
    let img = t.rasterize_viewport(&fonts, 100.0, 100.0, 2.0);
    let px = |x: usize, y: usize| {
        let i = (y * 200 + x) * 4;
        (img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3])
    };
    assert_eq!(px(50, 50), (0, 255, 0, 255));
    assert_eq!(px(150, 150), (0, 0, 255, 255));
}

#[test]
fn css_transform_origin_on_svg_elements() {
    // `transform-origin` as a presentation attribute; an invalid one is
    // ignored (SVG elements default to 0 0).
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
      <rect x="50" width="50" height="50" fill="#00ff00" transform="rotate(90)" transform-origin="50px 0"/>
      <rect width="10" height="10" fill="#0000ff" transform="translate(90 90)" transform-origin="top 100%"/>
    </svg>"##;
    let t = SvgTree::parse(svg).expect("parses");
    let fonts = FontContext::new();
    let img = t.rasterize(&fonts, 100, 100);
    let px = |x: usize, y: usize| {
        let i = (y * 100 + x) * 4;
        (img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3])
    };
    // Rotated a quarter turn about (50, 0): (50..100, 0..50) → (0..50, 0..50).
    assert_eq!(px(25, 25), (0, 255, 0, 255));
    assert_eq!(px(75, 25).3, 0);
    assert_eq!(px(95, 95), (0, 0, 255, 255));
}

#[test]
fn root_background_paints_the_image_canvas() {
    let t = SvgTree::parse(r#"<svg style="background: green" xmlns="http://www.w3.org/2000/svg" width="100" height="100"></svg>"#).unwrap();
    let img = t.rasterize_viewport(&fonts(), 100.0, 100.0, 1.0);
    assert_eq!(img.pixel(50, 50), [0, 128, 0, 255]);
    let t = SvgTree::parse(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><style>svg { background-color: #00f }</style></svg>"#).unwrap();
    assert_eq!(t.rasterize(&fonts(), 20, 20).pixel(1, 1), [0, 0, 255, 255]);
    let t = SvgTree::parse(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#).unwrap();
    assert_eq!(t.rasterize(&fonts(), 10, 10).pixel(1, 1)[3], 0);
}

#[test]
fn zero_sized_viewbox_renders_nothing() {
    let t = SvgTree::parse(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 0"><rect width="100%" height="100%" fill="lime"/></svg>"#).unwrap();
    assert_eq!(t.rasterize(&fonts(), 10, 10).pixel(5, 5)[3], 0);
}

#[test]
fn empty_viewboxes_hide_nested_viewports_and_use_instances_from_paint_and_hits() {
    let fonts = fonts();
    for (vb, visible) in [
        ("0 0 0 12", false), ("0,0,12,-0", false),
        ("0 0 12 12", true), ("0 0 -12 12", true), ("0 0 bad 0 12", true),
    ] {
        let rect = r#"<rect width="12" height="12" fill="lime"/>"#;
        for content in [
            format!(r#"<svg overflow="visible" viewBox="{vb}">{rect}</svg>"#),
            format!(r##"<defs><svg id="a" viewBox="{vb}">{rect}</svg></defs><use href="#a"/>"##),
            format!(r##"<symbol id="a" overflow="visible" viewBox="{vb}">{rect}</symbol><use href="#a"/>"##),
        ] {
            let xml = format!(r#"<svg width="12" height="12">{content}</svg>"#);
            let tree = SvgTree::parse(&xml).unwrap();
            assert_eq!(tree.rasterize(&fonts, 12, 12).pixel(6, 6)[3] != 0, visible, "{xml}");
            let hits = tree.hit_test(&fonts, Rect::new(0.0, 0.0, 12.0, 12.0), false, 6.0, 6.0);
            assert_eq!(!hits.is_empty(), visible, "{xml}");
        }
    }
}

#[test]
fn empty_viewbox_on_a_pattern_overrides_its_template() {
    for (base, own, visible) in [
        ("0 0 12 12", "0 0 0 12", false), ("0 0 12 0", "0 0 12 12", true),
        ("0 0 12 0", "0 0 -1 12", false), ("0 0 12 12", "0 0 -1 12", true),
    ] {
        let xml = format!(r##"<svg width="12" height="12"><defs>
            <pattern id="a" width="1" height="1" viewBox="{base}"><rect width="12" height="12" fill="lime"/></pattern>
            <pattern id="b" href="#a" viewBox="{own}"/>
            </defs><rect width="12" height="12" fill="url(#b) red"/></svg>"##);
        let tree = SvgTree::parse(&xml).unwrap();
        let px = tree.rasterize(&fonts(), 12, 12).pixel(6, 6);
        assert_eq!(px, if visible { [0, 255, 0, 255] } else { [0; 4] }, "{xml}");
    }
}

#[test]
fn fragment_viewbox_replaces_the_root_even_when_one_is_empty() {
    let fonts = fonts();
    for (root, selected, visible) in [("0 0 8 8", "0 0 0 8", false), ("0 0 8 0", "0 0 8 8", true)] {
        let xml = format!(r#"<svg width="8" height="8" viewBox="{root}"><view id="detail" viewBox="{selected}"/>
            <rect width="8" height="8" fill="lime"/></svg>"#);
        for id in ["detail".into(), format!("svgView(viewBox({selected}))")] {
            let tree = SvgTree::parse_view(&xml, None, Some(&id)).unwrap();
            assert_eq!(tree.rasterize(&fonts, 8, 8).pixel(4, 4)[3] != 0, visible, "{xml}#{id}");
            let Some(crate::filter::FilterImage::Svg(image)) = crate::filter::FilterImage::parse_svg(&xml, Some(&id), None) else { panic!() };
            assert_eq!(image.0.rasterize(&fonts, 8, 8).pixel(4, 4)[3] != 0, visible, "filter {xml}#{id}");
        }
    }
}

#[test]
fn hit_testing_follows_pointer_events_and_painted_areas() {
    let t = SvgTree::parse(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50" width="200" height="100">
        <rect x="10" y="10" width="20" height="20" stroke-width="10"/>
        <circle cx="70" cy="25" r="15" fill="none" stroke="blue" stroke-width="4" pointer-events="visibleStroke"/>
        <rect x="40" y="40" width="5" height="5" visibility="hidden" pointer-events="painted"/>
    </svg>"#).unwrap();
    let fonts = fonts();
    // The viewBox scales by 2 into the 200×100 destination.
    let hits = |x: f32, y: f32| t.hit_test(&fonts, Rect::new(0.0, 0.0, 200.0, 100.0), false, x, y).len();
    assert_eq!(hits(40.0, 40.0), 1, "rect fill");
    assert_eq!(hits(12.0, 12.0), 0, "unpainted stroke");
    assert_eq!(hits(140.0, 50.0), 0, "circle hole");
    assert_eq!(hits(140.0 + 30.0, 50.0), 1, "circle stroke");
    assert_eq!(hits(85.0, 85.0), 1, "hidden but painted");
    assert_eq!(hits(250.0, 50.0), 0, "outside the viewport");
}

/// The ink of `svg` (a text at `x="50%"`) inside `cols` x `rows`.
fn ink(svg: &str, cols: std::ops::Range<u32>, rows: std::ops::Range<u32>) -> u32 {
    let t = SvgTree::parse(svg).unwrap();
    let img = t.rasterize(&fonts(), 200, 60);
    let mut n = 0;
    for x in cols {
        for y in rows.clone() {
            if img.pixel(x, y)[3] > 100 {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn text_position_in_percent_and_dominant_baseline() {
    let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60">"##;
    // `x="50%"` with `text-anchor: middle` is centred on the viewport.
    let centred = format!(r##"{head}<text x="50%" y="40" text-anchor="middle" font-size="30" fill="#000">HH</text></svg>"##);
    assert!(ink(&centred, 70..130, 10..42) > 50);
    assert_eq!(ink(&centred, 0..60, 0..60), 0);
    // `dominant-baseline: central` puts the middle of the em box on `y`.
    let central = format!(r##"{head}<text x="10" y="30" dominant-baseline="central" font-size="30" fill="#000">HH</text></svg>"##);
    let plain = format!(r##"{head}<text x="10" y="30" font-size="30" fill="#000">HH</text></svg>"##);
    assert!(ink(&central, 0..200, 14..46) > 50);
    assert_eq!(ink(&central, 0..200, 0..8), 0);
    assert!(ink(&plain, 0..200, 8..30) > 50);
    assert_eq!(ink(&plain, 0..200, 32..60), 0);
}

#[test]
fn baseline_shift_raises_a_tspan_and_its_descendants() {
    let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60">"##;
    let at = |attr: &str| format!(r##"{head}<text x="10" y="40" font-size="20" fill="#000"><tspan {attr}>H<tspan>H</tspan></tspan></text></svg>"##);
    let rows = |attr: &str| {
        let t = SvgTree::parse(&at(attr)).unwrap();
        let img = t.rasterize(&fonts(), 200, 60);
        let lit: Vec<u32> = (0..60).filter(|&y| (0..200).any(|x| img.pixel(x, y)[3] > 100)).collect();
        (lit[0], lit[lit.len() - 1])
    };
    let plain = rows("");
    let up = rows(r#"baseline-shift="10""#);
    let sup = rows(r#"baseline-shift="super""#);
    let sub = rows(r#"baseline-shift="sub""#);
    // (The inner tspan moves with the shifted one.)
    assert_eq!(plain.1 - up.1, 10);
    assert_eq!(plain.0 - up.0, 10);
    assert!(sup.0 < plain.0 && sub.1 > plain.1);
}

#[test]
fn markers_use_path_vertices_and_inherit_from_the_definition() {
    let svg = r##"<svg width="100" height="60">
      <defs fill="blue"><marker id="dot" markerWidth="8" markerHeight="8" refX="4" refY="4" markerUnits="userSpaceOnUse">
        <rect width="100%" height="100%"/>
      </marker></defs>
      <g fill="red" style="marker:url(#dot)">
        <path d="M10 10 H30 M50 10 H70" marker-end="none"/>
        <polygon points="10,40 30,40 30,50" marker-mid="none" fill="none"/>
        <rect x="60" y="40" width="10" height="10"/>
      </g>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 60);
    for (x, y) in [(10, 10), (30, 10), (50, 10), (10, 40)] {
        assert_eq!(image.pixel(x, y), [0, 0, 255, 255], "{x},{y}");
    }
    assert_eq!(image.pixel(70, 10)[3], 0);
    assert_eq!(image.pixel(30, 40)[3], 0);
    assert_eq!(image.pixel(60, 40), [255, 0, 0, 255]);
}

#[test]
fn markers_orient_and_clip_in_their_own_viewport() {
    let svg = r##"<svg width="80" height="60">
      <marker id="arm" refX="10" refY="12" viewBox="10 10 12 4"
              markerWidth="12" markerHeight="4" markerUnits="userSpaceOnUse" orient="auto-start-reverse">
        <rect x="10" y="10" width="40" height="4" fill="lime"/>
      </marker>
      <path d="M20 20 H40 V40" style="marker:url(#arm)" fill="none"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 80, 60);
    for (x, y) in [(10, 20), (46, 26), (40, 49)] {
        assert_eq!(image.pixel(x, y), [0, 255, 0, 255], "{x},{y}");
    }
    for (x, y) in [(5, 20), (30, 20), (50, 30), (40, 55)] {
        assert_eq!(image.pixel(x, y)[3], 0, "{x},{y}");
    }
}

#[test]
fn markers_respect_paint_order_and_break_reference_cycles() {
    let svg = r##"<svg width="60" height="60">
      <marker id="m" markerWidth="4" markerHeight="4" refY="2">
        <path d="M0 2H1" marker-start="url(#m)"/>
        <rect width="4" height="4" fill="red"/>
      </marker>
      <g stroke="blue" stroke-width="4" marker-start="url(#m)">
        <line x1="10" x2="40" y1="15" y2="15"/>
        <line x1="10" x2="40" y1="40" y2="40" paint-order="markers"/>
      </g>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 60, 60);
    assert_eq!(image.pixel(20, 15), [255, 0, 0, 255]);
    assert_eq!(image.pixel(20, 40), [0, 0, 255, 255]);
    assert_eq!(image.pixel(20, 45), [255, 0, 0, 255]);
    assert_eq!(image.pixel(30, 45)[3], 0);
}

#[test]
fn marker_context_paint_tracks_use_instances_and_current_color() {
    let svg = r##"<svg width="80" height="40">
      <defs>
        <rect id="square" width="12" height="12" color="purple" fill="context-stroke" stroke="context-fill" stroke-width="4"/>
        <marker id="m" markerUnits="userSpaceOnUse" overflow="visible">
          <use href="#square" fill="context-fill" stroke="context-stroke"/>
        </marker>
      </defs>
      <path d="M10 10H30" color="red" fill="currentColor" stroke="lime" marker-start="url(#m)"/>
      <use href="#square" x="45" y="10" fill="blue" stroke="none"/>
      <rect x="65" y="10" width="10" height="10" fill="context-fill"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 80, 40);
    assert_eq!(image.pixel(15, 15), [0, 255, 0, 255]);
    assert_eq!(image.pixel(10, 15), [128, 0, 128, 255], "currentColor resolves on the receiving shape");
    assert_eq!(image.pixel(45, 15), [0, 0, 255, 255]);
    assert_eq!(image.pixel(50, 15)[3], 0);
    assert_eq!(image.pixel(70, 15)[3], 0);
}

#[test]
fn marker_context_gradient_uses_the_referencing_shapes_transform_and_bounds() {
    let svg = r##"<svg width="100" height="70">
      <linearGradient id="lg"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
      <marker id="m" markerUnits="userSpaceOnUse" overflow="visible">
        <rect width="20" height="20" transform="translate(40 5) rotate(90)" fill="context-fill"/>
      </marker>
      <g transform="translate(5 10) scale(1.5 .75)">
        <path d="M0 0H60V40H0Z" marker-start="url(#m)" fill="url(#lg)"/>
      </g>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 70);
    for x in 37..62 {
        assert_eq!(image.pixel(x, 20), image.pixel(x, 35), "the gradient must continue through the marker at {x}");
    }
}

#[test]
fn markers_outside_the_path_box_share_its_opacity_layer() {
    let svg = r##"<svg width="100" height="70">
      <marker id="cap" markerUnits="userSpaceOnUse" markerWidth="20" markerHeight="20">
        <rect width="20" height="20" fill="blue"/>
      </marker>
      <path d="M10 5H30" marker-end="url(#cap)" opacity="0.5"/>
      <g opacity="0.5"><path d="M10 40H30" marker-end="url(#cap)"/></g>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 70);
    for y in [20, 55] {
        assert!((127..=128).contains(&image.pixel(45, y)[3]), "marker alpha at {y}");
    }
}

#[test]
fn marker_context_gradient_survives_filtered_offscreen_rendering() {
    let svg = r##"<svg width="100" height="70">
      <linearGradient id="lg"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
      <marker id="m" markerUnits="userSpaceOnUse" overflow="visible">
        <rect x="30" y="5" width="25" height="15" filter="brightness(1)" fill="context-fill"/>
      </marker>
      <path d="M10 15H90V55H10Z" fill="url(#lg)" marker-start="url(#m)"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 70);
    for x in 41..63 {
        assert_eq!(image.pixel(x, 25), image.pixel(x, 45), "the filtered marker keeps the original paint at {x}");
    }
}

#[test]
fn marker_context_pattern_repeats_outside_the_shape_box() {
    let svg = r##"<svg width="100" height="70">
      <pattern id="grid" width="0.5" height="1" patternContentUnits="objectBoundingBox">
        <rect width="0.25" height="1" fill="blue"/>
      </pattern>
      <marker id="m" markerUnits="userSpaceOnUse" overflow="visible">
        <rect x="20" width="20" height="10" fill="context-fill"/>
      </marker>
      <path d="M10 10H30V20H10Z" fill="url(#grid)" marker-start="url(#m)"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 70);
    for x in [12, 22, 32, 42] {
        assert_eq!(image.pixel(x, 15), [0, 0, 255, 255], "the pattern continues at {x}");
        assert_eq!(image.pixel(x + 5, 15)[3], 0);
    }
}

#[test]
fn svg_context_paint_keeps_quoted_reference_and_color_fallback() {
    let svg = r##"<svg width="100" height="70">
      <linearGradient id="lg)"><stop stop-color="red"/></linearGradient>
      <marker id="m" markerUnits="userSpaceOnUse" overflow="visible">
        <rect width="15" height="15" fill="context-fill"/>
        <rect x="20" width="15" height="15" fill="context-stroke" color="blue"/>
      </marker>
      <path d="M10 10H60" fill="url('#lg)') lime" stroke="url('#absent)') currentColor" marker-start="url(#m)"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 70);
    assert_eq!(image.pixel(15, 15), [255, 0, 0, 255]);
    assert_eq!(image.pixel(35, 15), [0, 0, 255, 255]);
}

#[test]
fn thin_strokes_paint_and_hit_in_transformed_user_units() {
    let tree = SvgTree::parse(r#"<svg width="64" height="64" viewBox="0 0 1 1">
        <path d="M0 .5H1" stroke="blue" stroke-width=".03125" fill="none" pointer-events="stroke"/>
    </svg>"#).unwrap();
    let fonts = fonts();
    let img = tree.rasterize(&fonts, 64, 64);
    for y in 26..38 {
        let inside = (31..=32).contains(&y);
        let hit = tree.hit_test(&fonts, Rect::new(0.0, 0.0, 64.0, 64.0), false, 32.5, y as f32 + 0.5);
        assert_eq!(img.pixel(32, y)[3] != 0, inside, "paint at {y}");
        assert_eq!(!hit.is_empty(), inside, "hit at {y}");
    }
}

#[test]
fn css_paths_override_raw_d_and_keep_attribute_error_recovery() {
    let tree = SvgTree::parse(r#"<svg width="100" height="80">
      <style>
        .route { d: path('M10 10H80'); }
        .route { d: path('M10 30H90V'); }
        .parent { d: path('M20 50H70'); }
      </style>
      <g stroke="red" stroke-width="4" fill="none">
        <path class="route" d="M10 20H80"/>
        <path d="M10 30H80V"/>
        <path d="M10 40H80" style="d:none"/>
        <g class="parent"><path d="M10 60H80" style="d:inherit"/></g>
      </g>
    </svg>"#).unwrap();
    let image = tree.rasterize(&fonts(), 100, 80);
    for y in [10, 30, 50] { assert_eq!(image.pixel(40, y), [255, 0, 0, 255], "paint at {y}"); }
    for y in [20, 40, 60] { assert_eq!(image.pixel(40, y)[3], 0, "empty at {y}"); }
}

#[test]
fn svg_paint_expressions_resolve_on_the_receiving_element() {
    let tree = SvgTree::parse(r##"<svg width="100" height="40">
      <g color="blue" fill="color-mix(in srgb, currentColor 50%, blue)"
         stroke="url(#absent) rgb(from currentColor b r g)" stroke-width="8">
        <rect x="10" y="10" width="30" height="20" color="red"/>
        <rect x="60" y="10" width="30" height="20" color="lime"/>
      </g>
    </svg>"##).unwrap();
    let image = tree.rasterize(&fonts(), 100, 40);
    assert_eq!(image.pixel(20, 20), [128, 0, 128, 255]);
    assert_eq!(image.pixel(70, 20), [0, 128, 128, 255]);
    assert_eq!(image.pixel(10, 20), [0, 255, 0, 255]);
    assert_eq!(image.pixel(60, 20), [0, 0, 255, 255]);
}

#[test]
fn svg_paint_expressions_reject_bad_components_and_deep_nesting() {
    use crate::style::parse_paint;
    for invalid in [
        "color-mix(in srgb, currentColor, bogus)",
        "color-mix(in srgb, red, currentColor) red",
        "url(#none) url(#nested) currentColor",
    ] {
        assert!(parse_paint(invalid).is_none());
    }
    let deep = format!("{}currentColor{}", "color-mix(in srgb, blue, ".repeat(512), ")".repeat(512));
    assert!(parse_paint(&deep).is_none());
}

#[test]
fn svg_text_visibility_keeps_advance_and_allows_descendant_overrides() {
    let fonts = fonts();
    let render = |body: &str| {
        let s = format!(r#"<svg width="300" height="80">{body}</svg>"#);
        SvgTree::parse(&s).unwrap().rasterize(&fonts, 300, 80)
    };
    let expected = render(r#"<text x="5" y="60" font-size="54" fill="transparent">A<tspan>B<tspan fill="green">O</tspan></tspan>C</text>"#);
    assert!(expected.rgba.chunks_exact(4).any(|p| p[3] > 0));
    let image = render(r#"<text x="5" y="60" font-size="54" fill="green" visibility="hidden">A<tspan display="none">ZZ</tspan><tspan>B<tspan visibility="visible">O</tspan></tspan>C</text>"#);
    assert!(image.rgba == expected.rgba);

    let clip = |visibility: &str| render(&format!(r##"<clipPath id="hole">
        <text {visibility} x="5" y="60" font-size="54"><tspan visibility="visible">O</tspan></text>
        </clipPath><rect width="300" height="80" fill="green" clip-path="url(#hole)"/>"##));
    let visible = clip("");
    assert!(visible.rgba.chunks_exact(4).any(|p| p[3] > 0));
    assert!(visible.rgba == clip(r#"visibility="hidden""#).rgba);
}

#[test]
fn svg_text_transform_precedes_measurement_and_keeps_source_chunk_positions() {
    let fonts = fonts();
    let render = |attrs: &str, body: &str| {
        let s = format!(r#"<svg width="320" height="80"><g {attrs}>
            <text x="150" y="55" font-size="40" text-anchor="middle">{body}</text>
        </g></svg>"#);
        SvgTree::parse(&s).unwrap().rasterize(&fonts, 320, 80)
    };
    let cases = [
        (r#"style="text-transform:uppercase""#, r#"ßﬃ<tspan x="272">a</tspan>"#, r#"SSFFI<tspan x="272">A</tspan>"#),
        (r#"style="text-transform:capitalize""#, "hel<tspan>lo wo</tspan>rld", "Hel<tspan>lo Wo</tspan>rld"),
        (r#"style="text-transform:uppercase" lang="tr""#, r#"i<tspan style="text-transform:none">b</tspan>i"#, "İ<tspan>b</tspan>İ"),
    ];
    for (attrs, input, expected) in cases {
        let reference = render("", expected);
        assert!(reference.rgba.chunks_exact(4).any(|p| p[3] > 0));
        assert!(render(attrs, input).rgba == reference.rgba, "{input}");
    }
}

#[test]
fn svg_text_opacity_composites_the_whole_span_including_nested_content() {
    let fonts = fonts();
    let render = |body: &str| {
        let s = format!(r#"<svg width="240" height="100">{body}</svg>"#);
        SvgTree::parse(&s).unwrap().rasterize(&fonts, 240, 100)
    };
    // Two overlapping glyphs under one opacity must be composited once.
    let pair = r#"<tspan x="30">O</tspan><tspan x="30">O</tspan>"#;
    let reference = render(&format!(r#"<text y="75" font-size="60" fill="red" opacity=".5">{pair}</text>"#));
    assert!(reference.rgba.chunks_exact(4).any(|p| p[3] > 0));
    let image = render(&format!(r#"<text y="75" font-size="60" fill="red"><a opacity=".5">{pair}</a></text>"#));
    assert!(image.rgba == reference.rgba);
    let nested = render(r#"<text x="15" y="75" font-size="60"><tspan opacity=".5"><tspan opacity=".5">H</tspan></tspan><tspan x="135">H</tspan></text>"#);
    let max_alpha = |left, right| nested.rgba.chunks_exact(4).enumerate()
        .filter(|(i, _)| (left..right).contains(&(i % 240))).map(|(_, p)| p[3]).max().unwrap();
    assert!((62..=65).contains(&max_alpha(0, 100)));
    assert_eq!(max_alpha(120, 240), 255);
}

#[test]
fn svg_text_nested_opacity_matches_a_single_band_across_the_split() {
    let fonts = fonts();
    let mut body = "<tspan x='50'>H</tspan>".to_string();
    for _ in 0..5 {
        // Distinct ranges prevent merging the five nested groups.
        body = format!("<tspan opacity='.75'>{body}<tspan x='550'>H</tspan></tspan>");
    }
    let render = |height, shift| {
        let s = format!("<svg width='512' height='{height}'><g transform='translate(0 {shift})'>
            <text y='470' font-size='220'>{body}</text></g></svg>");
        SvgTree::parse(&s).unwrap().rasterize(&fonts, 512, height)
    };
    let whole = render(512, 0);
    let slice = render(100, -360);
    assert!(slice.rgba.chunks_exact(4).any(|p| p[3] > 45));
    assert!(whole.rgba[360 * 512 * 4..460 * 512 * 4] == slice.rgba[..]);
}

#[test]
fn svg_text_opacity_includes_strokes_outside_the_scaled_font_box() {
    let fonts = fonts();
    let svg = r#"<svg width="150" height="120"><text transform="translate(70 65) scale(.05)" font-size="100">
        <tspan fill="none" stroke="red" stroke-width="40" vector-effect="non-scaling-stroke" opacity=".5">H</tspan>
        </text></svg>"#;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts, 150, 120);
    let alpha = image.rgba.chunks_exact(4).map(|p| p[3]).max().unwrap();
    assert!((126..=129).contains(&alpha), "peak alpha {alpha}");
}

#[test]
fn svg_paint_servers_with_singular_matrices_use_the_declared_fallback() {
    let svg = r##"<svg width="250" height="50">
        <linearGradient id="l" gradientTransform="scale(0)">
            <stop stop-color="red"/><stop offset="1" stop-color="red"/>
        </linearGradient>
        <radialGradient id="r" gradientTransform="matrix(1 2 3 6 4 5)">
            <stop stop-color="red"/>
        </radialGradient>
        <pattern id="p" width="1" height="1" patternTransform="scale(1 0)">
            <rect width="200" height="50" fill="red"/>
        </pattern>
        <linearGradient id="t" href="#r" gradientTransform="scale(1e-8)"/>
        <g color="lime">
            <rect x="200" width="50" height="50" fill="url(#t) lime"/>
            <rect width="50" height="50" fill="url(#l) currentColor"/>
            <rect x="50" width="50" height="50" fill="url(#r) lime"/>
            <rect x="100" width="50" height="50" fill="url(#p) lime"/>
            <rect x="155" y="5" width="40" height="40" fill="url(#l)" stroke="url(#l) lime" stroke-width="8"/>
        </g>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 250, 50);
    for x in [25, 75, 125, 155] {
        assert_eq!(image.pixel(x, 25), [0, 255, 0, 255], "x={x}");
    }
    assert_eq!(image.pixel(175, 25)[3], 0);
    assert_eq!(image.pixel(225, 25), [255, 0, 0, 255]);
}

#[test]
fn svg_paint_server_templates_inherit_only_when_the_transform_is_unspecified() {
    let fonts = fonts();
    for (attr, inherit) in [
        ("", true), ("  ", true), ("bad", true), ("scale(1) broken", true),
        ("scale(1 1e)", true), ("scale(1)", false),
    ] {
        let svg = format!(r##"<svg width="100" height="100">
            <linearGradient id="a" gradientTransform="scale(2)">
                <stop offset=".5" stop-color="lime"/><stop offset=".5" stop-color="red"/>
            </linearGradient>
            <linearGradient id="g" href="#a" gradientTransform="{attr}"/>
            <pattern id="b" patternUnits="userSpaceOnUse" width="100" height="100" patternTransform="scale(2)">
                <rect width="100" height="100" fill="red"/><rect width="50" height="100" fill="lime"/>
            </pattern>
            <pattern id="p" href="#b" patternTransform="{attr}"/>
            <rect width="100" height="50" fill="url(#g)"/>
            <rect y="50" width="100" height="50" fill="url(#p)"/>
        </svg>"##);
        let image = SvgTree::parse(&svg).unwrap().rasterize(&fonts, 100, 100);
        for y in [25, 75] {
            let expected = if inherit { [0, 255, 0, 255] } else { [255, 0, 0, 255] };
            assert_eq!(image.pixel(75, y), expected, "{attr:?} y={y}");
        }
    }
}

#[test]
fn svg_paint_server_styles_override_attributes_in_standalone_images() {
    let svg = r##"<svg width="100" height="100">
        <style>.stretch { transform:scale(2) }</style>
        <linearGradient id="a" gradientTransform="scale(1)" class="stretch">
            <stop offset=".5" stop-color="lime"/><stop offset=".5" stop-color="red"/>
        </linearGradient>
        <pattern id="p" patternUnits="userSpaceOnUse" width="100" height="100"
            patternTransform="scale(2)" class="stretch" style="transform:none">
            <rect width="100" height="100" fill="red"/><rect width="50" height="100" fill="lime"/>
        </pattern>
        <rect width="100" height="50" fill="url(#a)"/>
        <rect y="50" width="100" height="50" fill="url(#p)"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 100);
    assert_eq!(image.pixel(75, 25), [0, 255, 0, 255]);
    assert_eq!(image.pixel(75, 75), [255, 0, 0, 255]);
}

#[test]
fn svg_local_paint_fragments_decode_once_before_id_lookup() {
    let svg = r##"<svg width="200" height="50">
        <linearGradient id="a.b"><stop stop-color="lime"/></linearGradient>
        <linearGradient id="café" href="#a%2eb"/>
        <linearGradient id="%61"><stop stop-color="blue"/></linearGradient>
        <rect width="50" height="50" fill="url(#%61.b) red"/>
        <rect x="50" width="50" height="50" fill="url('#caf%C3%A9') red"/>
        <rect x="100" width="50" height="50" fill="url(#%2561) red"/>
        <rect x="155" y="5" width="40" height="40" fill="url('#%欠') lime"
              stroke="url(#%61%2eb) red" stroke-width="8"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 200, 50);
    for x in [25, 75, 155, 175] {
        assert_eq!(image.pixel(x, 25), [0, 255, 0, 255], "x={x}");
    }
    assert_eq!(image.pixel(125, 25), [0, 0, 255, 255]);
}

#[test]
fn svg_local_use_and_marker_fragments_preserve_literal_plus_signs() {
    let svg = r##"<svg width="100" height="50">
        <defs>
            <rect id="a+b" width="50" height="50" fill="lime"/>
            <marker id="m+n" markerWidth="10" markerHeight="10">
                <rect width="10" height="10" fill="blue"/>
            </marker>
        </defs>
        <use href="#%61+b"/>
        <path d="M75 20H90" marker-start="url(#m+%6e)"/>
    </svg>"##;
    let image = SvgTree::parse(svg).unwrap().rasterize(&fonts(), 100, 50);
    assert_eq!(image.pixel(25, 25), [0, 255, 0, 255]);
    assert_eq!(image.pixel(80, 25), [0, 0, 255, 255]);
}

#[test]
fn svg_concentric_radial_gradients_use_the_inherited_focal_radius() {
    let fonts = fonts();
    let raster = |attr: &str, stops: [&str; 3]| {
        let svg = format!(r##"<svg width="128" height="64">
            <radialGradient id="base" fr="25%"/>
            <radialGradient id="r" {attr}>
                <stop offset="{}" stop-color="blue"/>
                <stop offset="{}" stop-color="lime"/>
                <stop offset="{}" stop-color="red"/>
            </radialGradient>
            <rect width="128" height="64" fill="url(#r)"/>
        </svg>"##, stops[0], stops[1], stops[2]);
        SvgTree::parse(&svg).unwrap().rasterize(&fonts, 128, 64)
    };
    let ordinary = ["0", ".5", "1"];
    let annulus = raster("", [".5", ".75", "1"]);
    for attr in [r##"href="#base""##, r#"r="50%" fr=".25" fx="50%" fy=".5""#] {
        let image = raster(attr, ordinary);
        assert!(image.rgba == annulus.rgba, "mismatch for {attr}");
    }
    let reversed = raster(r#"r=".25" fr=".5""#, ordinary);
    assert_eq!(reversed.pixel(64, 32), [255, 0, 0, 255]);
    assert_eq!(reversed.pixel(0, 0), [0, 0, 255, 255]);
    let equal = raster(r#"r=".25" fr=".25""#, ordinary);
    assert_eq!(equal.pixel(64, 32), [255, 0, 0, 255]);
    let full = raster("", ordinary);
    for attr in [r##"href="#base" fr="0""##, r#"fr="-1""#] {
        let image = raster(attr, ordinary);
        assert!(image.rgba == full.rgba, "mismatch for {attr}");
    }
}

#[test]
fn svg_concentric_radial_spreads_repeat_the_annulus_in_user_space() {
    let fonts = fonts();
    for (spread, sample) in [("repeat", 131), ("reflect", 144)] {
        let svg = format!(r##"<svg width="200" height="41">
            <radialGradient id="r" gradientUnits="userSpaceOnUse" cx="100.5" cy="20.5"
                r="50" fr="25" spreadMethod="{spread}">
                <stop stop-color="blue"/><stop offset="1" stop-color="red"/>
            </radialGradient>
            <rect width="200" height="41" fill="url(#r)"/>
        </svg>"##);
        let image = SvgTree::parse(&svg).unwrap().rasterize(&fonts, 200, 41);
        assert_eq!(image.pixel(106, 20), image.pixel(sample, 20), "{spread}");
        assert_eq!(image.pixel(106, 20), image.pixel(156, 20), "{spread}");
        assert_ne!(image.pixel(106, 20), image.pixel(137, 20), "{spread}");
    }
}

#[test]
fn svg_opacity_functions_share_the_numeric_and_percentage_domains() {
    let f = fonts();
    for (value, alpha) in [
        ("calc(10% + 10%)", 51), ("max(0.2, 0.6)", 153),
        ("calc(100% * 4)", 255), ("calc(-0.2)", 0),
    ] {
        let xml = format!(r##"<svg width="36" height="12">
            <defs><linearGradient id="g"><stop stop-opacity="{value}"/></linearGradient></defs>
            <rect width="12" height="12" fill-opacity="{value}"/>
            <path d="M12,6 H24" stroke="black" stroke-width="8" style="stroke-opacity:{value}"/>
            <rect x="24" width="12" height="12" fill="url(#g)"/>
        </svg>"##);
        let img = SvgTree::parse(&xml).unwrap().rasterize(&f, 36, 12);
        for x in [6, 18, 30] {
            assert_eq!(img.pixel(x, 6)[3], alpha, "{value} x={x}");
        }
    }
}

#[test]
fn svg_text_line_breaks_start_new_anchored_runs() {
    let fonts = fonts();
    for anchor in ["start", "middle", "end"] {
        let render = |style: &str, body: &str| {
            let svg = format!(r#"<svg width="320" height="160">
                <g style="{style}"><text x="155" y="30" text-anchor="{anchor}" font-size="24">{body}</text></g>
            </svg>"#);
            SvgTree::parse(&svg).unwrap().rasterize(&fonts, 320, 160)
        };
        let expected = render("", r#"Alpha<tspan x="155" y="70">Beta</tspan><tspan x="155" y="150">Z</tspan>"#);
        let actual = render("white-space:pre-line;line-height:40px", "Alpha   \n  Beta\r\n \nZ");
        assert!(expected.rgba.chunks_exact(4).any(|p| p[3] > 0));
        assert!(expected.rgba == actual.rgba, "anchor {anchor}");
        assert!(actual.rgba != render("white-space:normal", "Alpha   \n  Beta\r\n \nZ").rgba);
    }
}

#[test]
fn svg_text_line_breaks_keep_the_span_style_and_reset_word_boundaries() {
    let fonts = fonts();
    let render = |style: &str, body: &str| {
        let svg = format!(r#"<svg width="260" height="120"><style>text {{ {style} }}</style>
            <text x="15" y="40" font-size="32"><tspan opacity=".6" fill="green">{body}</tspan></text>
        </svg>"#);
        SvgTree::parse(&svg).unwrap().rasterize(&fonts, 260, 120)
    };
    let expected = render("", r#"Ab<tspan x="15" y="88">Cd</tspan>"#);
    let actual = render("white-space:pre-wrap;line-height:1.5;text-transform:capitalize", "ab\ncd");
    assert!(expected.rgba == actual.rgba);
    let spaced = render("white-space:pre;line-height:48px", "Ab\n  Cd");
    assert!(spaced.rgba != expected.rgba);
    let fallback = render("white-space:pre-line;line-height:48px", "Ab\n  Cd");
    assert!(fallback.rgba == expected.rgba);
}

#[test]
fn svg_text_line_breaks_keep_blank_lines_compact_and_share_paint() {
    let source = format!(r#"<svg><text x="12" y="30" white-space="pre-line" style="line-height:2px"
        stroke-dasharray="4 1 3 2">A{}B
C</text></svg>"#, "\n".repeat(8192));
    let tree = SvgTree::parse(&source).unwrap();
    let (node, text) = tree.built.nodes.iter().find_map(|node| match &node.kind {
        crate::parse::Kind::Text(text) => Some((node, text)),
        _ => None,
    }).unwrap();
    assert_eq!(text.chunks.len(), 3);
    assert!(std::sync::Arc::ptr_eq(&text.chunks[0].spec, &text.chunks[2].spec));
    let base = crate::style::Props::default().inherit(&node.spec, 100.0);
    let runs = crate::paint::layout_text(&fonts(), text, &base, 100.0);
    assert_eq!(runs.len(), 3);
    assert_eq!((runs[0].x, runs[0].y), (12.0, 30.0));
    assert_eq!((runs[1].x, runs[1].y), (12.0, 30.0 + 8192.0 * 2.0));
    assert_eq!((runs[2].x, runs[2].y), (12.0, 32.0 + 8192.0 * 2.0));
    assert_eq!(runs[1].style.props.stroke_dasharray.len(), 4);
    assert!(std::rc::Rc::ptr_eq(&runs[0].style, &runs[2].style));
}

#[test]
fn svg_text_line_breaks_cross_spans_and_leave_legacy_space_handling_alone() {
    let fonts = fonts();
    let render = |attrs: &str, body: &str| {
        let svg = format!(r#"<svg width="200" height="120"><text x="100" y="40"
            text-anchor="end" font-size="32" {attrs}>{body}</text></svg>"#);
        SvgTree::parse(&svg).unwrap().rasterize(&fonts, 200, 120)
    };
    let expected = render("", r#"<tspan>A</tspan><tspan x="100" y="88">B</tspan>"#);
    let actual = render(r#"style="white-space-collapse:preserve-breaks;line-height:150%""#,
        "<tspan>A </tspan>\n<tspan> B</tspan>");
    assert!(expected.rgba == actual.rgba);
    let spaced = render("", r#"<tspan>A</tspan> <tspan x="100" y="88">B</tspan>"#);
    assert!(spaced.rgba != expected.rgba);
    let legacy = render(r#"xml:space="preserve""#, "A\n  B");
    assert!(legacy.rgba == render(r#"white-space="pre""#, "A   B").rgba);
    let style = r#"white-space="pre-line" style="line-height:48px""#;
    assert!(render(style, "A \nB").rgba == expected.rgba);
    assert!(render(style, "A\u{a0}\nB").rgba != expected.rgba);
}

#[test]
fn svg_text_line_breaks_do_not_shift_opacity_groups_past_blank_spans() {
    let fonts = fonts();
    let render = |body: &str| {
        let svg = format!(r#"<svg width="200" height="120"><text x="10" y="40"
            style="white-space:pre-line;line-height:48px" font-size="32">{body}</text></svg>"#);
        SvgTree::parse(&svg).unwrap().rasterize(&fonts, 200, 120)
    };
    let expected = render(r#"A<tspan opacity=".4" x="10" y="88">B</tspan>"#);
    let actual = render("A<tspan> </tspan>\n<tspan opacity=\".4\">B</tspan>");
    assert!(expected.rgba == actual.rgba);
}

#[test]
fn svg_text_position_lists_follow_addressable_characters_and_clusters() {
    let fonts = fonts();
    let render = |body: &str| {
        let svg = format!(r#"<svg width="300" height="150"><g font-size="32">{body}</g></svg>"#);
        SvgTree::parse(&svg).unwrap().rasterize(&fonts, 300, 150)
    };
    let list = render(r#"<text x="10,60,110 205" y="40 60 100 120">a&#x301;bC</text>"#);
    let spans = render(r#"<text><tspan x="10" y="40">a&#x301;</tspan><tspan x="110" y="100">b</tspan><tspan x="205" y="120">C</tspan></text>"#);
    assert!(list.rgba.chunks_exact(4).any(|p| p[3] > 0));
    assert!(list.rgba == spans.rgba);
    let repeated = render(r#"<text x="5" y="70 70 70 70 70">office</text>"#);
    let single = render(r#"<text x="5" y="70">office</text>"#);
    assert!(repeated.rgba == single.rgba);
}

#[test]
fn svg_text_position_lists_inherit_and_do_not_change_opacity_ranges() {
    let fonts = fonts();
    let render = |body: &str| {
        let svg = format!(r#"<svg width="300" height="130"><g font-size="40">{body}</g></svg>"#);
        SvgTree::parse(&svg).unwrap().rasterize(&fonts, 300, 130)
    };
    let list = render(r#"<text x="10% 66 122 90%" y="50">A<tspan opacity=".6" x="85 95" y="90">BB</tspan>C</text>"#);
    let spans = render(r#"<text x="30" y="50">A<tspan opacity=".6" x="85" y="90">B<tspan x="95">B</tspan></tspan><tspan x="270">C</tspan></text>"#);
    assert!(list.rgba == spans.rgba);
    let spaced = render(r#"<text x="30 120 195" y="65" text-anchor="middle">    ABC    </text>"#);
    let anchored = render(r#"<text x="30" y="65" text-anchor="middle">A<tspan x="120">B</tspan><tspan x="195">C</tspan></text>"#);
    assert!(spaced.rgba == anchored.rgba);
}

#[test]
fn svg_text_length_adjusts_the_total_before_anchoring_and_absolute_positions() {
    fn layout(source: &str) -> Vec<(f32, f32)> {
        let tree = SvgTree::parse(source).unwrap();
        let (node, text) = tree.built.nodes.iter().find_map(|node| match &node.kind {
            crate::parse::Kind::Text(text) => Some((node, text)),
            _ => None,
        }).unwrap();
        let base = crate::style::Props::default().inherit(&node.spec, 100.0);
        crate::paint::layout_text(&fonts(), text, &base, 100.0).into_iter().map(|r| (r.x, r.width)).collect()
    }
    let runs = layout(r#"<svg width="300" height="100"><text x="60 160 260" text-anchor="end"
        font-size="32" textLength="40%" lengthAdjust="spacingAndGlyphs">XXX</text></svg>"#);
    assert_eq!(runs.len(), 3);
    for ((x, width), end) in runs.iter().zip([60.0, 160.0, 260.0]) {
        assert!((width - 40.0).abs() < 0.001 && (x + width - end).abs() < 0.001);
    }
    let spans = layout(r#"<svg><text x="20" font-size="32">A<tspan textLength="80"
        lengthAdjust="spacingAndGlyphs">X<tspan fill="red">XX</tspan></tspan>B</text></svg>"#);
    assert_eq!(spans.len(), 4);
    assert!((spans[1].1 + spans[2].1 - 80.0).abs() < 0.001);
    assert!((spans[3].0 - spans[1].0 - 80.0).abs() < 0.001);
    let unchanged = layout(r#"<svg><text>X</text></svg>"#);
    for bad in ["-3", "NaN", "bad"] {
        let invalid = format!(r#"<svg><text textLength="{bad}" lengthAdjust="spacingAndGlyphs">X</text></svg>"#);
        assert_eq!(unchanged, layout(&invalid));
    }
}

#[test]
fn svg_text_length_moves_glyphs_hits_and_clip_edges_together() {
    let fonts = fonts();
    let glyphs = r#"<text x="10" y="60" font-size="50" textLength="160" lengthAdjust="spacingAndGlyphs">XX</text>"#;
    let build = |body: &str| SvgTree::parse(&format!(r#"<svg width="240" height="100">{body}</svg>"#)).unwrap();
    let tree = build(glyphs);
    let image = tree.rasterize(&fonts, 240, 100);
    let hit = |x| !tree.hit_test(&fonts, Rect::new(0.0, 0.0, 240.0, 100.0), false, x, 44.0).is_empty();
    assert!(hit(165.0));
    assert!(!hit(175.0));
    let clipped = build(&format!(r#"<clipPath id="c">{glyphs}</clipPath>
        <rect width="240" height="100" clip-path="url(#c)"/>"#)).rasterize(&fonts, 240, 100);
    for pixels in [&image.rgba, &clipped.rgba] {
        let ink = |left, right| pixels.chunks_exact(4).enumerate()
            .filter(|(i, p)| (left..right).contains(&(i % 240)) && p[3] > 64).count();
        assert!(ink(130, 170) > 40);
        assert_eq!(ink(175, 240), 0);
    }
    assert!(image.rgba == clipped.rgba);
}

#[test]
fn svg_vertical_text_preserves_physical_coordinates_and_line_progression() {
    let fonts = fonts();
    let render = |body: &str| {
        let svg = format!(r#"<svg width="220" height="180"><g font-size="30">{body}</g></svg>"#);
        SvgTree::parse(&svg).unwrap().rasterize(&fonts, 220, 180)
    };
    for (mode, second) in [("vertical-lr", 150), ("vertical-rl", 50)] {
        let actual = render(&format!(r#"<g style="writing-mode:{mode}"><text x="100" y="12"
            style="white-space:pre-line;line-height:50px">Ab
Cd</text></g>"#));
        let expected = render(&format!(r#"<g transform="matrix(0 1 -1 0 0 0)" dominant-baseline="central">
            <text x="12" y="-100">Ab</text><text x="12" y="-{second}">Cd</text>
            </g>"#));
        assert!(expected.rgba.chunks_exact(4).any(|p| p[3] > 0));
        assert!(actual.rgba == expected.rgba, "mode {mode}");
    }
    let sideways = render(r#"<text x="75" y="160" style="writing-mode:sideways-lr">Hi</text>"#);
    let rotated = render(r#"<text x="-160" y="75" transform="matrix(0 -1 1 0 0 0)">Hi</text>"#);
    assert!(rotated.rgba == sideways.rgba);
}

#[test]
fn svg_vertical_text_uses_viewport_height_and_rotates_clip_and_hit_regions() {
    let fonts = fonts();
    let text = r#"<text style="writing-mode:vertical-rl" x="48" y="15" font-size="42"
        textLength="75%" lengthAdjust="spacingAndGlyphs">Tt</text>"#;
    let build = |body: &str| SvgTree::parse(&format!(r#"<svg width="100" height="200">{body}</svg>"#)).unwrap();
    let tree = build(text);
    let image = tree.rasterize(&fonts, 100, 200);
    let clipped = build(&format!(r#"<clipPath id="c">{text}</clipPath>
        <rect width="100" height="200" clip-path="url(#c)"/>"#)).rasterize(&fonts, 100, 200);
    assert!(image.rgba == clipped.rgba);
    let hit = |x, y| !tree.hit_test(&fonts, Rect::new(0.0, 0.0, 100.0, 200.0), false, x, y).is_empty();
    assert!(hit(48.0, 160.0));
    assert!(!hit(48.0, 175.0));
    assert!(!hit(85.0, 20.0));
}

#[test]
fn svg_text_spacing_keeps_glyph_cells_and_skips_hits_in_the_gaps() {
    let fonts = fonts();
    let glyphs = r#"<text x="210" y="65" font-size="32" text-anchor="end" textLength="180">HH</text>"#;
    let build = |body: &str| SvgTree::parse(&format!(r#"<svg width="240" height="100">{body}</svg>"#)).unwrap();
    let tree = build(glyphs);
    let image = tree.rasterize(&fonts, 240, 100);
    let hit = |x| !tree.hit_test(&fonts, Rect::new(0.0, 0.0, 240.0, 100.0), false, x, 52.0).is_empty();
    assert!(hit(42.0) && hit(198.0));
    assert!(!hit(25.0) && !hit(120.0) && !hit(215.0));
    let clipped = build(&format!(r#"<clipPath id="c">{glyphs}</clipPath>
        <rect width="240" height="100" clip-path="url(#c)"/>"#)).rasterize(&fonts, 240, 100);
    for pixels in [&image.rgba, &clipped.rgba] {
        let ink = |left, right| pixels.chunks_exact(4).enumerate()
            .filter(|(i, p)| (left..right).contains(&(i % 240)) && p[3] > 64).count();
        assert!(ink(30, 60) > 40 && ink(180, 210) > 40);
        assert_eq!(ink(65, 175), 0);
    }
    assert!(image.rgba == clipped.rgba);
}

#[test]
fn svg_text_spacing_applies_between_chunks_and_preserves_adjusted_descendants() {
    let layout = |body: &str| {
        let tree = SvgTree::parse(&format!(r#"<svg width="260" height="120">{body}</svg>"#)).unwrap();
        let (node, text) = tree.built.nodes.iter().find_map(|node| match &node.kind {
            crate::parse::Kind::Text(text) => Some((node, text)),
            _ => None,
        }).unwrap();
        let base = crate::style::Props::default().inherit(&node.spec, 100.0);
        crate::paint::layout_text(&fonts(), text, &base, 100.0).into_iter().map(|r| (r.x, r.width)).collect::<Vec<_>>()
    };
    let runs = layout(r#"<text x="130" y="30 50 70" font-size="20" text-anchor="middle"
        textLength="220" lengthAdjust="spacing">XXX</text>"#);
    assert_eq!(runs.len(), 3);
    for ((x, w), center) in runs.iter().zip([20.0 + runs[0].1 / 2.0, 130.0, 240.0 - runs[2].1 / 2.0]) {
        assert!((x + w / 2.0 - center).abs() < 0.001);
    }
    let nested = layout(r#"<text x="20" y="80" textLength="220">X<tspan textLength="80"
        lengthAdjust="spacingAndGlyphs">XX</tspan>X</text>"#);
    assert_eq!(nested.len(), 3);
    assert!((nested[1].0 - 90.0).abs() < 0.001 && (nested[1].1 - 80.0).abs() < 0.001);
    assert!((nested[2].0 + nested[2].1 - 240.0).abs() < 0.001);
    assert_eq!(layout(r#"<text textLength="200" text-anchor="end">X</text>"#),
        layout(r#"<text text-anchor="end">X</text>"#));
}

#[test]
fn svg_text_spacing_cannot_move_a_new_absolute_anchor() {
    let source = r#"<svg><text x="70 170 270" y="55" font-size="24"
        text-anchor="end" textLength="250">ABC</text></svg>"#;
    let tree = SvgTree::parse(source).unwrap();
    let (node, text) = tree.built.nodes.iter().find_map(|node| match &node.kind {
        crate::parse::Kind::Text(text) => Some((node, text)),
        _ => None,
    }).unwrap();
    let base = crate::style::Props::default().inherit(&node.spec, 100.0);
    let runs = crate::paint::layout_text(&fonts(), text, &base, 100.0);
    assert_eq!(runs.len(), 3);
    for (run, x) in runs.iter().zip([70.0, 170.0, 270.0]) {
        assert!((run.x + run.width - x).abs() < 0.001);
    }
}

#[test]
fn nested_svg_caps_both_raster_axes_without_changing_the_fitted_ratio() {
    fn build(width: f32, height: f32) -> SvgTree {
        SvgTree::parse(&format!(r#"<svg width="100" height="1300">
            <image width="100" height="1300"
               href="data:image/svg+xml,%3Csvg width='{width}' height='{height}'%3E%3Crect width='100%25' height='100%25' fill='lime'/%3E%3C/svg%3E"/>
        </svg>"#)).unwrap()
    }
    let tree = build(12.0, 1300.0);
    for tree in [&tree, &build(0.25, 900.0), &build(1300.0, 12.0)] {
        let image = tree.built.nodes.iter().find_map(|node| match &node.kind {
            crate::parse::Kind::Image { image, .. } => Some(image),
            _ => None,
        }).unwrap();
        assert!((1..=2048).contains(&image.width), "width: {}", image.width);
        assert!((1..=2048).contains(&image.height), "height: {}", image.height);
    }
    // A tall resource with a 12:1300 aspect ratio in a centered 100:1300
    // rectangle covers x=44..56 regardless of its sampling density.
    let drawn = tree.rasterize(&fonts(), 100, 1300);
    let alpha = |x: usize| drawn.rgba[(650 * 100 + x) * 4 + 3];
    assert!(alpha(45) > 200 && alpha(54) > 200);
    assert!(alpha(43) == 0 && alpha(56) == 0);
}

#[test]
fn svg_image_auto_size_uses_intrinsic_ratio_and_preserves_a_missing_ratio() {
    fn size(source: &str, attributes: &str) -> (f32, f32) {
        let xml = format!(r#"<svg width="300" height="180"><image {attributes}
             href="data:image/svg+xml,%3Csvg {source}/%3E"/></svg>"#);
        let svg = SvgTree::parse(&xml).unwrap();
        svg.built.nodes.iter().find_map(|node| match &node.kind {
            crate::parse::Kind::Image { rect, .. } => Some((rect.w, rect.h)),
            _ => None,
        }).unwrap()
    }
    for source in ["width='80' height='40'", "viewBox='0 0 120 60'"] {
        assert_eq!(size(source, "height='30'"), (60.0, 30.0));
        assert_eq!(size(source, "width='48'"), (48.0, 24.0));
        assert_eq!(size(source, "width='0' height='30'"), (0.0, 30.0));
        assert_eq!(size(source, "width='20' height='24'"), (20.0, 24.0));
    }
    assert_eq!(size("", "height='30'"), (300.0, 30.0));
    assert_eq!(size("", "width='48'"), (48.0, 150.0));
    assert_eq!(size("width='40' viewBox='0 0 120 60'", ""), (40.0, 20.0));
}
