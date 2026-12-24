//! `clip-path`: basic shapes, reference boxes and `url()` clip paths clip
//! painting and hit testing; animations interpolate shapes.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn engine(scripting: bool) -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = scripting;
    e.loader.load_scripts = scripting;
    e
}

fn load(engine: &mut Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    engine.load_html(html, url, Viewport { width: 400.0, height: 300.0 })
}

/// RGB of the frame pixel at (x, y).
fn rgb(e: &Engine, page: &Page, x: u32, y: u32) -> (u8, u8, u8) {
    let f = e.snapshot(page);
    let i = ((y * f.width + x) * 4) as usize;
    (f.rgba[i], f.rgba[i + 1], f.rgba[i + 2])
}

const GREEN: (u8, u8, u8) = (0, 128, 0);
const WHITE: (u8, u8, u8) = (255, 255, 255);
const BLACK: (u8, u8, u8) = (0, 0, 0);

fn page(e: &mut Engine, clip: &str) -> Page {
    load(e, &format!("<!doctype html><style>body {{ margin: 0 }} #t {{ width: 200px; height: 100px; padding: 10px; border: 10px solid green; background: green; clip-path: {clip} }}</style><div id=t></div>"))
}

#[test]
fn replaced_image_follows_its_rounded_content_edge() {
    let mut e = engine(false);
    let p = load(&mut e, r#"<!doctype html><style>
        body { margin: 0 }
        img { display: block; width: 80px; height: 80px; padding: 4px;
              border: 4px solid transparent; border-top-left-radius: 36px }
        </style><img src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='80' height='80'%3E%3Crect width='80' height='80' fill='green'/%3E%3C/svg%3E">"#);
    assert_eq!(rgb(&e, &p, 9, 9), WHITE);
    assert_eq!(rgb(&e, &p, 45, 9), GREEN);
    assert_eq!(rgb(&e, &p, 86, 9), GREEN);
}

#[test]
fn circle_clips_painting_and_hit_testing() {
    let mut e = engine(true);
    // Border box 240x140, center (120, 70), radius 40.
    let mut p = page(&mut e, "circle(40px)");
    assert_eq!(rgb(&e, &p, 120, 70), GREEN);
    assert_eq!(rgb(&e, &p, 120, 25), WHITE);
    assert_eq!(rgb(&e, &p, 5, 5), WHITE);
    assert_eq!(e.eval_in_page(&mut p, "document.elementFromPoint(120, 70).id").trim_matches(|c| c == '"' || c == '\''), "t");
    assert_eq!(e.eval_in_page(&mut p, "document.elementFromPoint(5, 5).tagName").trim_matches(|c| c == '"' || c == '\''), "BODY");
}

#[test]
fn inset_with_reference_box() {
    let mut e = engine(false);
    // content-box: (20, 20) 200x100; inset(10px) leaves (30, 30)-(210, 110).
    let p = page(&mut e, "inset(10px) content-box");
    assert_eq!(rgb(&e, &p, 35, 35), GREEN);
    assert_eq!(rgb(&e, &p, 25, 35), WHITE);
    assert_eq!(rgb(&e, &p, 205, 105), GREEN);
    assert_eq!(rgb(&e, &p, 215, 105), WHITE);
}

#[test]
fn polygon_evenodd_leaves_a_hole() {
    let mut e = engine(false);
    let p = page(
        &mut e,
        "polygon(evenodd, 0 0, 240px 0, 240px 140px, 0 140px, 0 20px, 200px 20px, 200px 120px, 40px 120px, 40px 20px, 0 20px)",
    );
    assert_eq!(rgb(&e, &p, 10, 10), GREEN);
    assert_eq!(rgb(&e, &p, 120, 70), WHITE);
}

#[test]
fn geometry_box_alone_clips_to_the_box() {
    let mut e = engine(false);
    let p = page(&mut e, "padding-box");
    assert_eq!(rgb(&e, &p, 5, 5), WHITE);
    assert_eq!(rgb(&e, &p, 15, 15), GREEN);
}

#[test]
fn url_references_an_svg_clip_path() {
    let mut e = engine(false);
    let p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } #t { width: 100px; height: 100px; background: green; clip-path: url(#c) }</style>
        <div id=t></div><svg width=0 height=0><clipPath id=c clipPathUnits=objectBoundingBox><rect x=0.5 width=0.5 height=1 /></clipPath></svg>"#,
    );
    assert_eq!(rgb(&e, &p, 25, 50), WHITE);
    assert_eq!(rgb(&e, &p, 75, 50), GREEN);
}

#[test]
fn external_url_clips_nothing() {
    let mut e = engine(false);
    let p = page(&mut e, "url(other.svg#c)");
    assert_eq!(rgb(&e, &p, 5, 5), GREEN);
}

#[test]
fn clip_path_animation_interpolates_shapes() {
    let mut e = engine(true);
    let mut p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 }
        @keyframes k { from { clip-path: inset(0 0 0 0) } to { clip-path: inset(0 0 0 100px) } }
        #t { width: 100px; height: 100px; background: green; animation: k 1000s -500s linear }</style><div id=t></div>"#,
    );
    e.settle_for_snapshot(&mut p, std::time::Duration::from_millis(50));
    // Halfway: inset(0 0 0 50px).
    assert_eq!(rgb(&e, &p, 25, 50), WHITE);
    assert_eq!(rgb(&e, &p, 75, 50), GREEN);
}

#[test]
fn paused_animations_hold_their_time() {
    let mut e = engine(true);
    let mut p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 }
        @keyframes k { from { clip-path: inset(0 0 0 0) } to { clip-path: inset(0 0 0 100px) } }
        #t { width: 100px; height: 100px; background: green; animation: k 1s -0.5s linear paused }</style><div id=t></div>"#,
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    e.settle_for_snapshot(&mut p, std::time::Duration::from_millis(50));
    assert_eq!(rgb(&e, &p, 45, 50), WHITE);
    assert_eq!(rgb(&e, &p, 55, 50), GREEN);
}

#[test]
fn legacy_clip_applies_to_absolutely_positioned_boxes() {
    let mut e = engine(false);
    let p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } div { width: 100px; height: 100px; background: green; clip: rect(10px, auto, auto, 50px) }
        #a { position: absolute; top: 0; left: 0 } #b { margin-top: 150px }</style><div id=a></div><div id=b></div>"#,
    );
    assert_eq!(rgb(&e, &p, 25, 50), WHITE);
    assert_eq!(rgb(&e, &p, 75, 5), WHITE);
    assert_eq!(rgb(&e, &p, 75, 50), GREEN);
    // Not absolutely positioned: not clipped.
    assert_eq!(rgb(&e, &p, 25, 200), GREEN);
}

#[test]
fn corner_shape_and_border_shape_clip_the_background() {
    let mut e = engine(false);
    let p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } div { width: 100px; height: 100px; background: green }
        #a { border-radius: 50px; corner-shape: bevel } #b { border-shape: inset(20px) }</style><div id=a></div><div id=b></div>"#,
    );
    // Bevelled corners: a diamond.
    assert_eq!(rgb(&e, &p, 50, 50), GREEN);
    assert_eq!(rgb(&e, &p, 10, 10), WHITE);
    assert_eq!(rgb(&e, &p, 90, 90), WHITE);
    assert_eq!(rgb(&e, &p, 50, 150), GREEN);
    assert_eq!(rgb(&e, &p, 10, 110), WHITE);
}

#[test]
fn geometry_box_follows_corner_shape() {
    let mut e = engine(false);
    let p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } #c { width: 100px; height: 100px; border-radius: 50px; corner-shape: bevel; clip-path: border-box }
        #c > div { width: 200px; height: 200px; background: green }</style><div id=c><div></div></div>"#,
    );
    assert_eq!(rgb(&e, &p, 50, 50), GREEN);
    assert_eq!(rgb(&e, &p, 20, 20), WHITE);
    assert_eq!(rgb(&e, &p, 150, 50), WHITE);
}

#[test]
fn svg_url_clip_on_html_composes_paths_and_nested_clips() {
    let mut e = engine(true);
    let mut p = load(&mut e, r#"<!doctype html><style>body{margin:0}#t{background:green;width:160px;height:100px;clip-path:url(#c)}</style>
        <div id=t></div>
        <svg width=0 height=0><defs>
          <clipPath id=c clip-path='url(#outer)'>
            <rect x=10 width=80 height=100 clip-path='url(#first)' />
            <rect x=60 width=80 height=100 />
          </clipPath>
          <clipPath id=first clipPathUnits='objectBoundingBox'><rect width='.5' height='1'/></clipPath>
          <clipPath id=outer><rect id=crop x=20 width=100 height=80 /></clipPath>
        </defs></svg>"#);
    let check = |e: &mut Engine, p: &mut Page, x, y, hit| {
        assert_eq!(rgb(e,p,x,y), if hit { GREEN } else { WHITE }, "{x},{y}");
        let js = format!("document.elementFromPoint({x},{y}).id === 't'");
        assert_eq!(e.eval_in_page(p, &js), if hit { "true" } else { "false" });
    };
    for (x,y,hit) in [(12,20,false), (24,20,true), (55,20,false), (68,20,true), (118,20,true), (125,20,false), (24,88,false)] {
        check(&mut e,&mut p,x,y,hit);
    }
    e.eval_in_page(&mut p, "document.getElementById('crop').setAttribute('width','30')");
    e.present(&mut p);
    check(&mut e,&mut p,68,20,false);
}

#[test]
fn css_zoom_applies_once_to_svg_user_space_and_object_box_clips() {
    let mut e = engine(true);
    let mut p = load(&mut e, r#"<!doctype html><style>body{margin:0}#t{background:green;width:100px;height:80px;zoom:2;clip-path:url(#outer)}</style>
        <div id=t></div>
        <svg width=0 height=0><defs>
          <clipPath id=outer clipPathUnits='objectBoundingBox' clip-path='url(#inner)'><rect width='.75' height='.75' /></clipPath>
          <clipPath id=inner><rect width='50' height='80' /></clipPath>
        </defs></svg>"#);
    for (x, y, hit) in [(95, 114, true), (105, 114, false), (95, 125, false)] {
        assert_eq!(rgb(&e, &p, x, y), if hit { GREEN } else { WHITE });
        let js = format!("document.elementFromPoint({x},{y}).id === 't'");
        assert_eq!(e.eval_in_page(&mut p, &js), if hit { "true" } else { "false" });
    }
}

#[test]
fn inherited_clips_and_gradient_stops_follow_the_child_zoom() {
    let mut e = engine(true);
    let mut p = load(&mut e, r#"<!doctype html><style>
        body { margin: 0 }
        #outer { width:240px; height:120px; clip-path:inset(10px);
            background-image:linear-gradient(to right, green 18px, red 18px);
            background-size:0 0; background-repeat:no-repeat }
        #inner { width:80px; height:40px; zoom:3; clip-path:inherit; background-image:inherit }
        </style><div id=outer><div id=inner></div></div>"#);
    // The parent's clip starts at 10, the child's at 30 and its color
    // change at 54. An unscaled copy paints through the child's clip.
    assert_eq!(rgb(&e, &p, 24, 50), WHITE);
    assert_eq!(rgb(&e, &p, 48, 50), GREEN);
    assert_eq!(rgb(&e, &p, 60, 50), (255, 0, 0));
    let hits = e.eval_in_page(&mut p, "[24,48,60].map(x => document.elementFromPoint(x, 50).id).join('/')");
    assert_eq!(hits.trim_matches(['"', '\'']), "outer/inner/inner");
}

#[test]
fn border_shape_paints_the_border_along_one_shape_or_between_two() {
    let mut e = engine(true);
    let mut p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } div { width: 80px; height: 80px; background: green }
        #a { border: 20px solid black; border-shape: inset(0) }
        #b { width: 120px; height: 120px; border-color: black; border-shape: inset(0) inset(30px) }</style><div id=a></div><div id=b></div>"#,
    );
    // One shape: a 20px stroke centred on the half-border box.
    assert_eq!(rgb(&e, &p, 5, 60), BLACK);
    assert_eq!(rgb(&e, &p, 25, 60), GREEN);
    // Two shapes: the area between them, with the background inside the second.
    assert_eq!(rgb(&e, &p, 15, 180), BLACK);
    assert_eq!(rgb(&e, &p, 60, 180), GREEN);
    let js = "const d = document.getElementById('b'); d.style.borderShape = 'circle() border-box circle() padding-box'; getComputedStyle(d).borderShape";
    assert_eq!(e.eval_in_page(&mut p, js).trim_matches('\''), "circle() circle()");
}

#[test]
fn contents_and_border_area_backgrounds_follow_the_border_of_a_border_shape() {
    let mut e = engine(false);
    let p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } div { box-sizing: border-box; width: 100px; height: 100px; border: 20px solid black }
        #a, #b { overflow: hidden } #a { border-shape: inset(10px) } #b { border-shape: polygon(90% 10%, 10% 10%, 10% 90%, 90% 90%) }
        i { display: block; width: 200px; height: 200px; margin: -20px; background: green }
        #c { position: absolute; left: 150px; top: 50px; border-color: transparent; background: green border-area; border-shape: inset(-20px) }
        #d { position: absolute; left: 280px; top: 50px; border-color: transparent; background: linear-gradient(green, green) border-area; border-shape: inset(0) inset(10px) }
        </style><div id=a><i></i></div><div id=b><i></i></div><div id=c></div><div id=d></div>"#,
    );
    // One shape, 20px wide, along the edge of the shape: the contents
    // start where it ends, whatever the direction the shape is drawn in.
    for y in [50, 150] {
        assert_eq!(rgb(&e, &p, 13, y), BLACK, "{y}");
        assert_eq!(rgb(&e, &p, 26, y), BLACK, "{y}");
        assert_eq!(rgb(&e, &p, 33, y), GREEN, "{y}");
        assert_eq!(rgb(&e, &p, 67, y), GREEN, "{y}");
        assert_eq!(rgb(&e, &p, 74, y), BLACK, "{y}");
    }
    // `background-clip: border-area`: the background fills the border, also
    // where it leaves the border box, and nothing inside it.
    assert_eq!(rgb(&e, &p, 133, 100), GREEN);
    assert_eq!(rgb(&e, &p, 147, 100), GREEN);
    assert_eq!(rgb(&e, &p, 153, 100), WHITE);
    assert_eq!(rgb(&e, &p, 200, 100), WHITE);
    assert_eq!(rgb(&e, &p, 283, 100), GREEN);
    assert_eq!(rgb(&e, &p, 307, 100), GREEN);
    assert_eq!(rgb(&e, &p, 330, 100), WHITE);
}

#[test]
fn box_shadows_of_sharp_holes_and_empty_boxes() {
    let mut e = engine(false);
    let p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } #a { width: 100px; height: 100px; background: green; box-shadow: inset 30px 30px 0 -10px black }
        #b { width: 0; height: 0; margin-top: 50px; box-shadow: 50px 50px 0 50px green }</style><div id=a></div><div id=b></div>"#,
    );
    // The hole of a negative spread keeps the box's sharp corners.
    assert_eq!(rgb(&e, &p, 5, 50), BLACK);
    assert_eq!(rgb(&e, &p, 21, 21), GREEN);
    assert_eq!(rgb(&e, &p, 50, 200), GREEN);
}

#[test]
fn sliced_box_shadow_spills_past_the_last_column_fragment() {
    let mut e = engine(false);
    let p = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 }</style><div style="margin:50px; columns:3; column-fill:auto; gap:20px; width:340px; height:100px">
        <div style="box-shadow:5px 5px black; height:300px"></div></div>"#,
    );
    assert_eq!(rgb(&e, &p, 340, 152), BLACK);
    // The first column's bottom is a cut: no shadow below it.
    assert_eq!(rgb(&e, &p, 100, 152), WHITE);
}
