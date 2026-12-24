//! The draws of a WebGL canvas nobody sees are held back. Those of a canvas
//! drawn while it is out of the document must all be there once it is
//! inserted, whether or not the page asks to preserve the drawing buffer.
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use rabbithole_webgl::default_framebuffer_rasters as rasters;
use std::time::{Duration, Instant};

/// Frames 1 to 8 fill the canvas with blue in view. Then it is taken out of
/// the document, and ten frames each add one red stripe of 5 pixels, clearing
/// nothing. GAP frames without a drawing come between the two.
const HTML: &str = r#"<!doctype html><style>body{margin:0}canvas{display:block}#far{margin-top:4000px;height:4000px}</style>
<div id=top></div><div id=far></div>
<script>
const c = document.createElement('canvas'); c.width = 60; c.height = 50;
document.getElementById('top').appendChild(c);
const gl = c.getContext('webgl', OPTIONS);
let frame = 0;
function tick() {
  frame++;
  if (frame < 9) { gl.clearColor(0, 0, 1, 1); gl.clear(gl.COLOR_BUFFER_BIT); }
  if (frame === 9) { c.remove(); gl.enable(gl.SCISSOR_TEST); }
  if (frame >= 9 + GAP) { gl.scissor((frame - 9 - GAP) * 5, 0, 5, 50); gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); }
  if (frame < 18 + GAP) requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
</script>"#;

fn step(engine: &Engine, page: &mut Page, screen: &mut Canvas) {
    let _ = engine.tick(page);
    engine.render_damage(page, screen);
    std::thread::sleep(Duration::from_millis(5));
}

fn pixel(screen: &Canvas, x: usize, y: usize) -> (u32, u32, u32) {
    let p = screen.data[y * 400 + x];
    (p >> 16 & 255, p >> 8 & 255, p & 255)
}

/// Runs the animation, inserts the canvas in `parent` and scrolls to `scroll`.
/// Returns the draws rasterised while it was detached, and the screen.
fn run(options: &str, gap: u32, parent: &str, scroll: u32) -> (u64, Canvas) {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&HTML.replace("OPTIONS", options).replace("GAP", &gap.to_string()), Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 600. });
    let mut screen = Canvas::new(400, 600);
    let deadline = Instant::now() + Duration::from_secs(20);
    let last = (18 + gap).to_string();
    let mut before = None;
    loop {
        assert!(Instant::now() < deadline, "the animation did not end");
        step(&engine, &mut page, &mut screen);
        match engine.eval_in_page(&mut page, "frame").as_str() {
            "8" => before = Some(rasters()),
            now if now == last => break,
            _ => {}
        }
    }
    let detached = rasters() - before.expect("the last frame in view was seen");
    for _ in 0..4 {
        step(&engine, &mut page, &mut screen);
    }
    engine.eval_in_page(&mut page, &format!("document.getElementById('{parent}').appendChild(c); 0"));
    for _ in 0..4 {
        step(&engine, &mut page, &mut screen);
    }
    engine.eval_in_page(&mut page, &format!("window.scrollTo(0, {scroll}); 0"));
    for _ in 0..4 {
        step(&engine, &mut page, &mut screen);
    }
    (detached, screen)
}

/// What no stripe covers shows the page, or the blue of a preserved buffer.
fn check(options: &str, gap: u32, held_back: bool, rest: (u32, u32, u32)) {
    // In view at once, and out of sight until the page scrolls to it.
    for (parent, scroll, y) in [("top", 0, 25), ("far", 3900, 125)] {
        let (detached, screen) = run(options, gap, parent, scroll);
        let expected = if held_back { 0 } else { 10 };
        assert_eq!(detached, expected, "{options} gap {gap} {parent}: draws rasterised while detached");
        for stripe in 0..10 {
            assert_eq!(pixel(&screen, stripe * 5 + 2, y), (255, 0, 0), "{options} gap {gap} {parent}: stripe {stripe}");
        }
        assert_eq!(pixel(&screen, 55, y), rest, "{options} gap {gap} {parent}: outside the stripes");
    }
}

const WHITE: (u32, u32, u32) = (255, 255, 255);

#[test]
fn draws_held_back_while_detached_all_show_once_the_canvas_is_inserted() {
    check("{}", 0, true, WHITE);
    check("{ preserveDrawingBuffer: false }", 0, true, WHITE);
}

/// After a pause the first frames are drawn at once. Only a presentation
/// empties the buffer, so nothing is held back until the canvas is inserted.
#[test]
fn draws_of_an_animation_resumed_while_detached_all_show_once_inserted() {
    check("{}", 1, false, WHITE);
}

#[test]
fn a_preserved_buffer_drawn_while_detached_shows_all_of_it_once_inserted() {
    check("{ preserveDrawingBuffer: true }", 0, false, (0, 0, 255));
}
