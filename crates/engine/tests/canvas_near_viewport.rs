//! The engine tells a canvas whether anything of it can be seen soon, so a
//! page animating a canvas nobody sees can stop doing the drawing.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const HTML: &str = "<!doctype html><style>body{margin:0} canvas{display:block;width:100px;height:100px}</style>\
<canvas id=top></canvas>\
<canvas id=gone style='display:none'></canvas>\
<canvas id=hidden style='visibility:hidden'></canvas>\
<div style='height:5000px'></div>\
<canvas id=far></canvas>\
<div id=sticky style='position:sticky;top:0'><canvas id=pinned></canvas></div>\
<div id=scroller style='position:fixed;left:0;top:0;width:200px;height:200px;overflow:auto'>\
<div style='height:6000px'></div><canvas id=deep></canvas></div>";

fn load() -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(HTML, Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 600. });
    settle(&engine, &mut page);
    (engine, page)
}

fn settle(engine: &Engine, page: &mut Page) {
    for _ in 0..6 {
        let _ = engine.tick(page);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn near(page: &Page, id: &str) -> bool {
    page.canvas_near_viewport(page.doc.element_by_id(id).unwrap())
}

#[test]
fn canvases_far_from_the_viewport_or_without_a_box_are_out_of_sight() {
    let (_, page) = load();
    assert!(near(&page, "top"));
    assert!(!near(&page, "gone"), "display:none has no box");
    assert!(!near(&page, "hidden"), "visibility:hidden shows nothing");
    assert!(!near(&page, "far"), "5000 px below a 600 px viewport");
    assert!(near(&page, "pinned"), "a sticky box moves at paint time: unknown, so near");
}

#[test]
fn scrolling_the_page_or_a_scroller_brings_canvases_into_sight() {
    let (engine, mut page) = load();
    assert!(!near(&page, "deep"), "6000 px down in a 200 px scroller");
    engine.eval_in_page(&mut page, "document.getElementById('scroller').scrollTop = 5900; 0");
    settle(&engine, &mut page);
    assert!(near(&page, "deep"));
    engine.eval_in_page(&mut page, "window.scrollTo(0, 4800); 0");
    settle(&engine, &mut page);
    assert!(near(&page, "far"));
    assert!(!near(&page, "top"), "now 4800 px above the viewport");
}

/// A 2D canvas drawn every animation frame far below the viewport does not
/// make the page repaint; one in view does.
#[test]
fn drawing_in_a_2d_canvas_out_of_sight_asks_for_no_repaint() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        "<!doctype html><style>body{margin:0}canvas{display:block}</style>\
         <canvas id=near width=50 height=50></canvas><div style='height:6000px'></div><canvas id=far width=50 height=50></canvas>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 400., height: 600. },
    );
    settle(&engine, &mut page);
    let draw = |id: &str, n: u32| format!("var c=document.getElementById('{id}').getContext('2d'); c.fillStyle='rgb({n},0,0)'; c.fillRect(0,0,50,50); 0");
    let mut repaints = |id: &str| {
        // (The first drawing gives the canvas its bitmap.)
        engine.eval_in_page(&mut page, &draw(id, 10));
        let mut count = 0;
        for n in 1..=10u32 {
            let outcome = engine.eval_with_outcome(&mut page, &draw(id, n * 20)).1;
            if outcome.relayout | engine.tick(&mut page).relayout { count += 1; }
        }
        count
    };
    assert!(repaints("near") >= 8, "a canvas in view repaints with every change");
    assert_eq!(repaints("far"), 0, "a canvas far out of view does not");
}

/// An animation drawn in a WebGL canvas far below the viewport that stops
/// there: scrolled into view, the canvas shows its last frame, and the page
/// is repainted for it.
#[test]
fn a_finite_webgl_animation_run_out_of_sight_shows_its_last_frame_when_scrolled_in() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        r#"<!doctype html><style>body{margin:0}canvas{display:block}</style>
<div style="height:4000px"></div><canvas id=c width=50 height=50></canvas><div style="height:4000px"></div>
<script>
const gl = document.getElementById('c').getContext('webgl');
let frame = 0;
function tick() {
  gl.clearColor(++frame / 20, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT);
  if (frame < 20) requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
</script>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 400., height: 600. },
    );
    let start = rabbithole_webgl::default_framebuffer_rasters();
    let mut screen = rabbithole_engine::gfx::Canvas::new(400, 600);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "frame") != "20" {
        assert!(std::time::Instant::now() < deadline, "the animation did not end");
        let _ = engine.tick(&mut page);
        engine.render_damage(&mut page, &mut screen);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let drawn = rabbithole_webgl::default_framebuffer_rasters() - start;
    assert!(drawn <= 4, "{drawn} frames of 20 were rasterised out of sight");
    engine.eval_in_page(&mut page, "window.scrollTo(0, 3900); 0");
    let _ = engine.tick(&mut page);
    engine.render_damage(&mut page, &mut screen);
    // The canvas is at y = 4000 - 3900.
    let pixel = screen.data[125 * 400 + 25];
    assert_eq!((pixel >> 16 & 255, pixel >> 8 & 255, pixel & 255), (255, 0, 0), "the last frame: {pixel:08x}");
    assert_eq!(rabbithole_webgl::default_framebuffer_rasters() - start, drawn + 1);
}

const WRAPPED: &str = r#"<!doctype html><style>body{margin:0}canvas{display:block}</style>
<div id=box style="transform:translateY(5000px)"><canvas id=c width=50 height=50></canvas></div>
<script>
const gl = document.getElementById('c').getContext('webgl');
let frame = 0;
window.paint = (r, g) => { gl.clearColor(r, g, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); };
function tick() {
  paint(++frame / 20, 0);
  if (frame < 20) requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
</script>"#;

/// The page embedding its animation the way the application does: paint after
/// a tick that asks for it.
struct Shown {
    engine: Engine,
    page: Page,
    screen: rabbithole_engine::gfx::Canvas,
}

impl Shown {
    fn animated_out_of_sight(layers: bool) -> Shown {
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = engine.load_html(WRAPPED, Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 600. });
        engine.set_compositor_layers(&mut page, layers);
        let start = rabbithole_webgl::default_framebuffer_rasters();
        let mut shown = Shown { engine, page, screen: rabbithole_engine::gfx::Canvas::new(400, 600) };
        shown.until("the animation ends", |s| s.engine.eval_in_page(&mut s.page, "frame") == "20");
        let drawn = rabbithole_webgl::default_framebuffer_rasters() - start;
        assert!(drawn <= 4, "{drawn} frames of 20 were rasterised out of sight");
        shown
    }
    fn step(&mut self) {
        if self.engine.tick(&mut self.page).relayout {
            self.engine.render_damage(&mut self.page, &mut self.screen);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    fn until(&mut self, what: &str, done: impl Fn(&mut Shown) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done(self) {
            assert!(std::time::Instant::now() < deadline, "{what}: not in time, pixel {:08x}", self.screen.data[25 * 400 + 25]);
            self.step();
        }
    }
    fn pixel(&self) -> (u32, u32, u32) {
        let p = self.screen.data[25 * 400 + 25];
        (p >> 16 & 255, p >> 8 & 255, p & 255)
    }
    fn run(&mut self, src: &str) {
        let outcome = self.engine.eval_with_outcome(&mut self.page, src).1;
        if outcome.relayout {
            self.engine.render_damage(&mut self.page, &mut self.screen);
        }
    }
}

#[test]
fn a_canvas_brought_into_view_by_a_transform_transition_shows_its_last_frame() {
    for layers in [false, true] {
        let mut s = Shown::animated_out_of_sight(layers);
        s.run("const b = document.getElementById('box'); b.style.transition = 'transform 0.2s linear'; b.style.transform = 'none'; 0");
        s.until(&format!("transition, layers {layers}"), |s| s.pixel() == (255, 0, 0));
    }
}

#[test]
fn a_canvas_brought_into_view_by_a_script_animation_shows_its_last_frame() {
    for layers in [false, true] {
        let mut s = Shown::animated_out_of_sight(layers);
        s.run("document.getElementById('box').animate([{transform: 'translateY(5000px)'}, {transform: 'none'}], {duration: 200, fill: 'forwards'}); 0");
        s.until(&format!("script animation, layers {layers}"), |s| s.pixel() == (255, 0, 0));
    }
}

#[test]
fn a_canvas_redrawn_while_the_tab_is_hidden_shows_it_when_shown_and_seen() {
    let mut s = Shown::animated_out_of_sight(false);
    s.engine.set_page_visibility(&mut s.page, true);
    s.run("paint(0, 1); 0");
    s.step();
    s.engine.set_page_visibility(&mut s.page, false);
    s.step();
    s.run("document.getElementById('box').style.transform = 'none'; 0");
    s.until("scrolled in after hidden", |s| s.pixel() == (0, 255, 0));
    // In view while hidden.
    s.engine.set_page_visibility(&mut s.page, true);
    s.run("paint(1, 1); 0");
    s.engine.set_page_visibility(&mut s.page, false);
    s.until("in view after hidden", |s| s.pixel() == (255, 255, 0));
}
