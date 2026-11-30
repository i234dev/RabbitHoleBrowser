//! Pages that pan and zoom a big scene with one CSS transform on a
//! container (maps, timelines, canvases of cards): painting, offsets and
//! `wheel` input.

use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

fn engine(scripting: bool) -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = scripting;
    e.loader.load_scripts = scripting;
    e
}

fn load(engine: &mut Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 })
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// RGB of the canvas pixel at (x, y).
fn rgb(c: &Canvas, x: u32, y: u32) -> (u8, u8, u8) {
    let p = c.data[(y * c.width + x) as usize];
    (((p >> 16) & 0xff) as u8, ((p >> 8) & 0xff) as u8, (p & 0xff) as u8)
}

#[test]
fn svg_attribute_composes_with_individual_transforms_but_css_transform_overrides_it() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } svg { display: block }</style>
        <svg width="160" height="120">
          <rect width="20" height="10" fill="lime" transform="scale(2)" style="translate: 30px 20px"/>
          <rect y="60" width="12" height="12" fill="lime" transform="translate(40 0)" style="translate: 30px; transform: none"/>
          <rect y="80" width="12" height="12" fill="lime" transform="translate(40 0)" style="transform: initial"/>
        </svg>"#,
    );
    let mut canvas = Canvas::new(800, 600);
    e.render(&page, &mut canvas, 0.0, 0.0);
    assert_eq!(rgb(&canvas, 60, 30), (0, 255, 0));
    assert_eq!(rgb(&canvas, 80, 50), (255, 255, 255));
    assert_eq!(rgb(&canvas, 35, 65), (0, 255, 0));
    assert_eq!(rgb(&canvas, 75, 65), (255, 255, 255));
    assert_eq!(rgb(&canvas, 5, 85), (0, 255, 0));
    assert_eq!(rgb(&canvas, 45, 85), (255, 255, 255));
}

/// Children laid out far outside the viewport inside a scaled-down
/// container are painted where the transform puts them: culling used to
/// compare their untransformed rects with the viewport (layout and
/// rasterizer), so only what sat near the origin showed.
#[test]
fn scaled_container_paints_children_laid_out_beyond_the_viewport() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<!doctype html><style>
        html, body { margin: 0; height: 100%; overflow: hidden; background: #fff }
        #stage { position: fixed; inset: 0; overflow: hidden }
        #scene { position: absolute; left: 0; top: 0; transform-origin: 0 0; transform: translate(10px, 10px) scale(0.05) }
        .item { position: absolute; width: 1000px; height: 1000px; background: rgb(255, 0, 0) }
        .clip { position: absolute; width: 1000px; height: 1000px; background: rgb(0, 0, 255); border-radius: 30px; overflow: hidden; contain: paint }
        .over { position: absolute; width: 1000px; height: 1000px; background: rgb(0, 128, 0) }
        .over::after { content: ''; position: absolute; inset: 0; background: rgb(255, 165, 0) }
        </style>
        <div id="stage"><div id="scene">
          <div class="item" style="left: 0; top: 0"></div>
          <div class="item" style="left: 4000px; top: 0"></div>
          <div class="item" style="left: 14000px; top: 0"></div>
          <div class="clip" style="left: 14000px; top: 4000px"></div>
          <div class="over" style="left: 14000px; top: 8000px"></div>
        </div></div>"#,
    );
    let mut c = Canvas::new(800, 600);
    e.render(&page, &mut c, 0.0, 0.0);
    // Each 1000px item is 50px on screen at 10 + left / 20.
    assert_eq!(rgb(&c, 35, 35), (255, 0, 0));
    assert_eq!(rgb(&c, 235, 35), (255, 0, 0));
    assert_eq!(rgb(&c, 735, 35), (255, 0, 0));
    assert_eq!(rgb(&c, 735, 235), (0, 0, 255));
    assert_eq!(rgb(&c, 735, 435), (255, 165, 0));
    // Between items: background.
    assert_eq!(rgb(&c, 400, 35), (255, 255, 255));
}

/// `offsetParent` is the nearest positioned (or transformed) ancestor, a
/// table cell for static elements, or the body; offsets are measured from
/// its padding edge (from the page for a static body). It used to be the
/// body for every element, so offsets inside positioned containers were
/// page offsets.
#[test]
fn offset_parent_and_offsets_follow_positioned_ancestors() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<!doctype html><style>
        body { margin: 8px }
        #outer { position: absolute; left: 100px; top: 50px; width: 600px; height: 400px; border: 5px solid black }
        #mid { margin: 20px; padding: 10px }
        #inner { position: relative; top: 7px; height: 30px }
        #moved { position: absolute; left: 300px; top: 300px; transform: scale(0.5); width: 100px; height: 100px }
        #deep { position: absolute; left: 12px; top: 34px; width: 10px; height: 10px }
        </style>
        <p id="first">x</p>
        <div id="outer"><div id="mid"><div id="inner">a</div></div><div id="moved"><div id="deep"></div></div></div>
        <table><tr><td id="cell"><span id="incell">c</span></td></tr></table>"#,
    );
    let r = eval(
        &e,
        &mut page,
        "var q = (id) => document.getElementById(id); \
         [q('inner').offsetParent.id, q('inner').offsetTop, q('inner').offsetLeft, \
          q('mid').offsetParent.id, q('mid').offsetTop, \
          q('deep').offsetParent.id, q('deep').offsetTop, q('deep').offsetLeft, \
          q('outer').offsetParent.tagName, q('outer').offsetTop, q('outer').offsetLeft, \
          q('first').offsetParent.tagName, q('first').offsetTop, q('first').offsetLeft, \
          q('incell').offsetParent.id, String(document.body.offsetParent), document.body.offsetTop].join()",
    );
    assert_eq!(r, "outer,37,30,outer,20,moved,34,12,BODY,50,100,BODY,16,8,cell,null,0");
    // Offsets ignore transforms; getBoundingClientRect() applies them
    // (#moved is scaled by half around its center at 455,405).
    let r = eval(&e, &mut page, "var b = document.getElementById('deep').getBoundingClientRect(); [b.x, b.y, b.width, b.height].join()");
    assert_eq!(r, "436,397,5,5");
}

#[test]
fn offset_parent_skips_foreign_shadow_scopes_without_changing_layout_offsets() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"<!doctype html><div id=container style="position:relative"></div>"#);
    let result = eval(&e, &mut page, r#"
        const container = document.getElementById('container');
        function check(mode) {
            const host = container.appendChild(document.createElement('div'));
            host.innerHTML = '<div id=assigned></div>';
            const assigned = host.firstElementChild;
            const root = host.attachShadow({mode});
            root.innerHTML = '<div id=relative style="position:relative;padding:45px 0 0 85px"><slot></slot><div id=own></div></div>';
            const mapped = assigned.offsetParent === container && assigned.offsetLeft === 85 && assigned.offsetTop === 45;
            const own = root.getElementById('own');
            const local = own.offsetParent === root.getElementById('relative') && own.offsetLeft === 85 && own.offsetTop === 45;
            root.innerHTML = '<div style="transform:translate(10px,10px)"><div style="position:fixed;padding:45px 0 0 85px"><slot></slot></div></div>';
            assigned.style.position = 'fixed';
            const contained = assigned.offsetParent === container && assigned.offsetLeft === 85 && assigned.offsetTop === 45;
            assigned.style.position = 'static';
            root.innerHTML = '<div id=fixed style="position:fixed;padding:45px 0 0 85px"><slot></slot></div>';
            const fixed = root.getElementById('fixed');
            const viewport = assigned.offsetParent === null && assigned.offsetLeft === 85 + fixed.offsetLeft && assigned.offsetTop === 45 + fixed.offsetTop;
            host.remove();
            return [mapped, local, contained, viewport].join(',');
        }
        const open = check('open');
        const closed = check('closed');
        const transformed = container.appendChild(document.createElement('div'));
        transformed.style.transform = 'translateX(10px)';
        transformed.innerHTML = '<div id=ordinary style="position:fixed;left:25px;top:15px"></div><dialog style="position:fixed"><div id=modalChild style="position:fixed"></div></dialog>';
        const ordinary = transformed.querySelector('#ordinary');
        const contained = ordinary.offsetParent === transformed && ordinary.offsetLeft === 25 && ordinary.offsetTop === 15;
        const dialog = transformed.querySelector('dialog');
        dialog.showModal();
        const modal = dialog.offsetParent === null && dialog.firstElementChild.offsetParent === null;
        [open, closed, contained, modal].join(';')
    "#);
    assert_eq!(result, "true,true,true,true;true,true,true,true;true;true");
}

#[test]
fn offset_parent_treats_nested_html_as_an_ordinary_element() {
    let mut e = engine(true);
    let mut page = load(&mut e, "<!doctype html><style>html { position: relative }</style><body></body>");
    let result = eval(&e, &mut page, r#"
        const root = document.documentElement;
        const nested = root.appendChild(document.createElement('html'));
        root.offsetParent === null && nested.offsetParent === root
    "#);
    assert_eq!(result, "true");
}

/// A `wheel` listener sees the wheel (with its deltas, position and
/// modifiers) and can cancel it: zoomable widgets take over the wheel
/// instead of the page scrolling.
#[test]
fn wheel_events_reach_listeners_and_can_be_cancelled() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<!doctype html><style>body { margin: 0 } #map { width: 400px; height: 300px } #tall { height: 3000px }</style>
        <div id="map"></div><div id="tall"></div>
        <script>
        window.log = [];
        document.getElementById('map').addEventListener('wheel', (e) => {
          log.push([e.constructor.name, e.deltaX, e.deltaY, e.deltaMode, e.clientX, e.clientY, e.ctrlKey, e.target.id, e.cancelable].join(':'));
          e.preventDefault();
        }, { passive: false });
        window.addEventListener('wheel', (e) => { log.push('window:' + e.defaultPrevented); });
        </script>"#,
    );
    let (prevented, _) = e.wheel(&mut page, 100.0, 120.0, 0.0, 53.0, Modifiers { ctrl: true, ..Default::default() });
    assert!(prevented);
    assert_eq!(eval(&e, &mut page, "log.join('|')"), "WheelEvent:0:53:0:100:120:true:map:true|window:true");
    // Outside the widget nobody cancels: the page scrolls as usual.
    let (prevented, _) = e.wheel(&mut page, 100.0, 500.0, 0.0, 40.0, Modifiers::default());
    assert!(!prevented);
    assert_eq!(e.wheel_listeners(&page), (true, true));
}

#[test]
fn motion_distance_moves_paint_hit_testing_and_client_rects_on_the_same_path() {
    let mut engine = engine(true);
    let mut page = load(&mut engine, r#"
        <!doctype html><style>
        body { margin: 0 }
        #target { position: absolute; left: 10px; top: 15px; width: 12px; height: 8px;
          background: red; transform-origin: 0 0; offset-anchor: 0 0;
          offset-path: path("M0 0 h100 v100"); offset-distance: 75%; }
        </style><div id="target"></div>"#);
    let result = eval(&engine, &mut page, r#"
        const el = document.getElementById('target'), r = el.getBoundingClientRect();
        [r.x,r.y,r.width,r.height].map(Math.round).concat(
          document.elementFromPoint(106,70) === el,
          Math.round(el.getClientRects()[0].x),
          getComputedStyle(el).offsetDistance).join('|')
    "#);
    assert_eq!(result,"102|65|8|12|true|102|75%");
    let mut canvas = Canvas::new(800,600);
    engine.render(&page,&mut canvas,0.0,0.0);
    assert_eq!(rgb(&canvas,106,70),(255,0,0));
    assert_ne!(rgb(&canvas,15,19),(255,0,0));
}

#[test]
fn offset_rotation_and_distance_animate_while_closed_paths_wrap() {
    let mut engine = engine(true);
    let mut page = load(&mut engine, r#"
        <!doctype html><style>body{margin:0}#block{position:relative;width:200px;height:100px}
        #box{width:12px;height:6px;offset-path:polygon(0 0,100px 0,100px 100px,0 100px);
        offset-distance:-25%;offset-anchor:left top;offset-rotate:0deg}</style>
        <div id="block"><div id="box"></div></div>"#);
    assert_eq!(eval(&engine,&mut page,r#"
        const box = document.getElementById('box'), r = box.getBoundingClientRect();
        const anim = box.animate([{offsetDistance:'-25%',offsetRotate:'0deg'},
                                  {offsetDistance:'75%',offsetRotate:'180deg'}],1000);
        anim.pause(); anim.currentTime = 500;
        const computed = getComputedStyle(box);
        [Math.round(r.x),Math.round(r.y),computed.offsetDistance,computed.offsetRotate].join('|')
    "#),"0|100|25%|90deg");
}
