//! An animated picture runs from the moment it can be seen, also when the
//! page does nothing else, and costs nothing while it cannot be seen.
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::{Duration, Instant};

/// A two-frame GIF as a `data:` URI, 60 ms per frame, played `plays` times (0: for ever).
fn gif_uri(plays: u16) -> String {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(if plays == 0 { Repeat::Infinite } else { Repeat::Finite(plays) }).unwrap();
        for c in [[255u8, 0, 0, 255], [0, 0, 255, 255]] {
            let mut b = image::RgbaImage::new(8, 8);
            b.pixels_mut().for_each(|p| *p = image::Rgba(c));
            enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(60, 1))).unwrap();
        }
    }
    let hex: String = bytes.iter().map(|b| format!("%{b:02x}")).collect();
    format!("data:image/gif,{hex}")
}

/// `GIF` in `body` stands for the picture's address.
fn load(body: &str, plays: u16) -> (Engine, Page, Canvas) {
    let mut engine = Engine::new_bundled_fonts_only();
    // (With an icon of its own: the page would ask the network for one, and look for it until the answer comes.)
    let icon = "<link rel=icon href='data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA='>";
    let html = format!("<!doctype html>{icon}<body style='margin:0'>{}", body.replace("GIF", &gif_uri(plays)));
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 600.0, height: 400.0 });
    let mut canvas = Canvas::new(600, 400);
    let _ = engine.render_damage(&mut page, &mut canvas);
    (engine, page, canvas)
}

/// Drive the page for `time` as an embedder does: a tick only when one is
/// due, then a paint. Returns the ticks and the frames of `#g` seen.
fn drive(engine: &Engine, page: &mut Page, canvas: &mut Canvas, time: Duration) -> (usize, Vec<usize>) {
    let (end, mut ticks, mut frames) = (Instant::now() + time, 0, Vec::new());
    while Instant::now() < end {
        let now = engine.start.elapsed().as_secs_f64() * 1000.0;
        if page.next_script_due().is_some_and(|due| due <= now) {
            let _ = engine.tick(page);
            ticks += 1;
            let _ = engine.render_damage(page, canvas);
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
        let g = page.doc.element_by_id("g").unwrap();
        if let Some(f) = page.images.get(&g).map(|i| i.current_frame()) {
            if frames.last() != Some(&f) {
                frames.push(f);
            }
        }
    }
    (ticks, frames)
}

fn runs_after(body: &str, change: &str) {
    let (engine, mut page, mut canvas) = load(body, 0);
    // Everything the load left to do.
    drive(&engine, &mut page, &mut canvas, Duration::from_millis(300));
    engine.eval_in_page(&mut page, change);
    let _ = engine.render_damage(&mut page, &mut canvas);
    let (_, frames) = drive(&engine, &mut page, &mut canvas, Duration::from_millis(1500));
    assert!(frames.len() > 2, "{change}: the picture stands still, frames {frames:?}");
}

#[test]
fn a_picture_a_script_displays_runs() {
    runs_after("<img id=g width=24 height=24 style='display:none' src='GIF'>", "document.getElementById('g').style.display = 'block'; 0");
}

#[test]
fn a_picture_the_layout_brings_into_view_runs() {
    runs_after("<div id=a style='height:5000px'></div><img id=g width=24 height=24 src='GIF'>", "document.getElementById('a').style.height = '10px'; 0");
}

#[test]
fn a_picture_an_inner_scroll_brings_into_view_runs() {
    runs_after(
        "<div id=s style='height:300px;overflow:auto'><div style='height:5000px'></div><img id=g width=24 height=24 src='GIF'></div>",
        "document.getElementById('s').scrollTop = 6000; 0",
    );
}

#[test]
fn a_picture_added_out_of_view_runs_once_the_page_scrolls_to_it() {
    let (engine, mut page, mut canvas) = load("<img id=g width=24 height=24 style='display:none' src='GIF'><div style='height:5000px'></div><div id=end></div>", 0);
    drive(&engine, &mut page, &mut canvas, Duration::from_millis(300));
    engine.eval_in_page(&mut page, "const g = document.getElementById('g'); document.getElementById('end').append(g); g.style.display = 'block'; 0");
    let _ = engine.render_damage(&mut page, &mut canvas);
    drive(&engine, &mut page, &mut canvas, Duration::from_millis(200));
    engine.set_page_scroll(&mut page, 0.0, 4600.0);
    let _ = engine.render_damage(&mut page, &mut canvas);
    let (_, frames) = drive(&engine, &mut page, &mut canvas, Duration::from_millis(1500));
    assert!(frames.len() > 2, "frames {frames:?}");
}

#[test]
fn a_picture_nobody_can_see_or_that_has_ended_costs_no_ticks() {
    let far = "<div style='height:5000px'></div><img id=g width=24 height=24 src='GIF'>";
    let hidden = "<img id=g width=24 height=24 style='display:none' src='GIF'>";
    let shown = "<img id=g width=24 height=24 src='GIF'>";
    for (body, plays) in [(far, 0), (hidden, 0), (shown, 1)] {
        let (engine, mut page, mut canvas) = load(&format!("{body}<p id=p>text</p>"), plays);
        drive(&engine, &mut page, &mut canvas, Duration::from_millis(1000));
        // A change that builds a new display list.
        engine.eval_in_page(&mut page, "document.getElementById('p').textContent = 'other'; 0");
        let _ = engine.render_damage(&mut page, &mut canvas);
        let (ticks, _) = drive(&engine, &mut page, &mut canvas, Duration::from_millis(100));
        assert!(ticks <= 5, "{body}: {ticks} ticks after a change");
        let (ticks, _) = drive(&engine, &mut page, &mut canvas, Duration::from_millis(500));
        assert_eq!(ticks, 0, "{body}: ticks at rest");
    }
}
