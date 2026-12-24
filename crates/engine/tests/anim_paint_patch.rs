//! An animated transform that moves nothing layout reads repaints without laying the page out again.
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

const SPINNER: &str = "<style>@keyframes spin{from{transform:rotate(0)}to{transform:rotate(360deg)}}\
#s{display:inline-block;width:24px;height:24px;border:4px solid #36c;border-top-color:transparent;border-radius:50%;animation:spin 1s linear infinite}\
#o{width:60px;height:60px;background:#c30;animation:grow 1s linear infinite alternate}\
@keyframes grow{from{width:60px}to{width:300px}}</style>";

fn page_html(extra: &str) -> String {
    let mut html = format!("<!doctype html><body style='margin:0;font:15px sans-serif'>{SPINNER}<header style='height:120px;padding:8px'><span id=s></span></header>{extra}");
    for i in 0..200 {
        html += &format!("<div style='padding:4px;border-bottom:1px solid #ccc'>Row {i} with some words to lay out</div>");
    }
    html
}

fn run(extra: &str, steps: usize) -> (rabbithole_engine::Page, Engine, Canvas) {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&page_html(extra), Url::parse("https://example.test/").unwrap(), Viewport { width: 600.0, height: 400.0 });
    let mut canvas = Canvas::new(600, 400);
    let _ = engine.render_damage(&mut page, &mut canvas);
    for _ in 0..steps {
        std::thread::sleep(Duration::from_millis(20));
        let _ = engine.tick(&mut page);
        let _ = engine.render_damage(&mut page, &mut canvas);
    }
    (page, engine, canvas)
}

#[test]
fn a_spinner_inside_its_ancestors_repaints_without_layout() {
    // `RH_NO_PAINT_PATCH=1` lays out for every step on purpose; there is nothing to count then.
    if std::env::var("RH_NO_PAINT_PATCH").is_ok_and(|v| v == "1") {
        return;
    }
    let (mut page, engine, canvas) = run("", 12);
    let st = page.incr.stats.clone();
    assert!(st.paint_only_patches >= 3, "patches: {}", st.paint_only_patches);
    assert!(st.layout_incremental <= 2, "layout passes while spinning: {}", st.layout_incremental);
    assert_matches_relayout(&engine, &mut page, &canvas);
}

fn assert_matches_relayout(engine: &Engine, page: &mut rabbithole_engine::Page, painted: &Canvas) {
    // The damage path expects an existing canvas. Rebuild the display
    // list at the same animation time, then paint every pixel from it.
    page.incr.invalidate_layout();
    engine.present(page);
    let mut fresh = Canvas::new(600, 400);
    engine.render(page, &mut fresh, 0.0, 0.0);
    let differences = painted.data.iter().zip(&fresh.data).filter(|(a, b)| a != b).count();
    assert_eq!(differences, 0, "pixels changed after a full layout");
}

#[test]
fn the_first_frame_matches_a_full_layout_before_the_animation_advances() {
    let (mut page, engine, canvas) = run("", 0);
    assert_matches_relayout(&engine, &mut page, &canvas);
}

#[test]
fn an_animation_that_changes_layout_still_lays_out() {
    let (page, _e, _c) = run("<div id=o></div>", 8);
    assert!(page.incr.stats.layout_incremental >= 4, "layout passes: {}", page.incr.stats.layout_incremental);
}

#[test]
fn moving_an_anchor_or_its_ancestor_needs_layout_even_inside_the_parent() {
    use rabbithole_engine::style::{Length, TransformOp};
    use std::rc::Rc;
    for (selector, can_patch) in [("main", false), ("section", false), ("article", true)] {
        let html = format!(
            "<!doctype html><style>body{{margin:0}}div{{width:400px;height:300px;contain:layout}}\
            main,section{{width:80px;height:80px}}main{{transform:translateX(0)}}\
            {selector}{{anchor-name:--pivot}}aside{{position:absolute;position-anchor:--pivot;\
            position-area:bottom right;width:100%;height:100%}}</style>\
            <div><main><section></section></main><aside></aside></div>"
        );
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 600.0, height: 400.0 });
        let node = page.doc.find_element("main").unwrap();
        let mut next = page.styles.get(node).unwrap().clone();
        Rc::make_mut(&mut next).transform = vec![TransformOp::Translate(Length::Px(30.0), Length::Px(0.0))];
        assert_eq!(page.layout.patch_paint_style(&page.doc, node, &next), can_patch, "anchor on {selector}");
    }
}

#[test]
fn a_transform_inside_a_parent_below_the_viewport_can_repaint_without_layout() {
    use rabbithole_engine::style::{Length, TransformOp};
    use std::rc::Rc;
    for (extra, dx, can_patch) in [
        ("", 40.0, true),
        ("", 260.0, false),
        ("aside{transform:translateX(220px)}", 40.0, false),
        ("aside{margin-left:220px}", 40.0, false),
        ("article{display:flex}section{flex:none;margin-right:-185px}", 40.0, false),
    ] {
        let html = format!(
            "<!doctype html><style>body{{margin:0}}div{{height:900px}}article{{height:0}}\
            section{{width:300px;height:180px}}main,aside{{width:80px;height:80px}}\
            main{{transform:translateX(0)}}{extra}</style>\
            <div></div><article><section><main><aside></aside></main></section></article>"
        );
        let mut e = Engine::new_bundled_fonts_only();
        let mut p = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 600.0, height: 400.0 });
        let node = p.doc.find_element("main").unwrap();
        let mut next = p.styles.get(node).unwrap().clone();
        Rc::make_mut(&mut next).transform = vec![TransformOp::Translate(Length::Px(dx), Length::Px(0.0))];
        let before = p.layout.box_of(&p.doc, node).unwrap().style.clone();
        let accepted = p.layout.patch_paint_style(&p.doc, node, &next);
        assert_eq!(accepted, can_patch, "shift {dx} with {extra}");
        let after = p.layout.box_of(&p.doc, node).unwrap();
        assert!(Rc::ptr_eq(&after.style, if accepted { &next } else { &before }));
    }
}

#[test]
fn a_distant_animated_element_matches_full_layout_after_scrolling_to_it() {
    let html = "<!doctype html><style>body{margin:0}header{height:900px}section{height:0}\
        article{width:300px;height:180px;padding:8px;overflow:auto}main{width:60px;height:60px;\
        animation:slide 60s linear infinite;background:red}aside{width:60px;height:40px;background:blue}\
        @keyframes slide{from{transform:translateX(1px)}to{transform:translateX(201px)}}\
        </style><header></header><section><article><main><aside></aside></main></article></section>";
    let mut e = Engine::new_bundled_fonts_only();
    let mut p = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 600.0, height: 400.0 });
    let parent = p.doc.find_element("article").unwrap();
    let extent = |p: &rabbithole_engine::Page| {
        let b = p.layout.box_of(&p.doc, parent).unwrap();
        (b.scroll_width, b.scroll_height)
    };
    e.tick(&mut p);
    e.present(&mut p);
    let initial = extent(&p);
    for _ in 0..4 {
        let before = p.incr.stats.paint_only_patches;
        e.start -= Duration::from_secs(10);
        e.tick(&mut p);
        e.present(&mut p);
        if std::env::var("RH_NO_PAINT_PATCH").as_deref() != Ok("1") {
            assert!(p.incr.stats.paint_only_patches > before);
        }
        let mut frame = Canvas::new(600, 400);
        e.render(&p, &mut frame, 0.0, 900.0);
        assert!(frame.data.iter().any(|&v| v != frame.data[0]));
        assert_eq!(extent(&p), initial);
        p.incr.invalidate_layout();
        e.present(&mut p);
        let mut fresh = Canvas::new(600, 400);
        e.render(&p, &mut fresh, 0.0, 900.0);
        assert!(frame.data == fresh.data);
        assert_eq!(extent(&p), initial);
    }
}

#[test]
fn animated_overflow_includes_descendant_transforms_and_line_fragments() {
    for content in ["<aside></aside>", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"] {
        let html = format!(
            "<!doctype html><style>body{{margin:0}}section{{width:300px;height:155px;overflow:auto}}\
            main{{width:80px;height:70px;white-space:nowrap;animation:move 20s linear infinite}}\
            aside{{width:80px;height:40px;transform:translateX(210px)}}\
            @keyframes move{{0%,10%,90%,100%{{transform:translateX(1px)}}40%,65%{{transform:translateX(41px)}}}}\
            </style><section><main>{content}</main></section>"
        );
        let mut e = Engine::new_bundled_fonts_only();
        let mut p = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 600.0, height: 400.0 });
        let parent = p.doc.find_element("section").unwrap();
        let width = |p: &rabbithole_engine::Page| p.layout.box_of(&p.doc, parent).unwrap().scroll_width;
        e.tick(&mut p);
        e.present(&mut p);
        let before = width(&p);
        for seconds in [10, 9] {
            e.start -= Duration::from_secs(seconds);
            e.tick(&mut p);
            e.present(&mut p);
            let actual = width(&p);
            if content.starts_with("<aside") {
                assert_eq!(e.scroll_at(&mut p, 120.0, 98.0, 80.0, 0.0), seconds == 10);
                let x = e.element_scroll(&p, parent).unwrap().0.0;
                assert_eq!(x, if seconds == 10 { 31.0 } else { 0.0 });
                e.set_element_scroll(&mut p, parent, 0.0, 0.0);
            }
            p.incr.invalidate_layout();
            e.present(&mut p);
            assert_eq!(actual, width(&p), "content {content} after {seconds}s");
            if seconds == 10 { assert!(actual > before); } else { assert_eq!(actual, before); }
        }
    }
}

/// A two-frame GIF as a `data:` URI; every frame shows for `delay_ms`.
fn gif_uri(delay_ms: u32) -> String {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for c in [[255u8, 0, 0, 255], [0, 0, 255, 255]] {
            let mut b = image::RgbaImage::new(8, 8);
            b.pixels_mut().for_each(|p| *p = image::Rgba(c));
            enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(delay_ms, 1))).unwrap();
        }
    }
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::from("data:image/gif;base64,");
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
        for k in 0..4 {
            out.push(if k <= chunk.len() { ABC[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// A compositor follows a spinner with layer properties alone, as long as nothing else changed
/// since the paint. A GIF in the page must not count as a change on every step: only a step that
/// really shows another frame of it does. Steps go on, `pause_ms` apart by turns, until `done`.
fn follow_steps(delay_ms: u32, pause_ms: &[u64], done: &dyn Fn(&[Step]) -> bool) -> Vec<Step> {
    let html = format!("<!doctype html><body style='margin:0'>{SPINNER}<header style='height:120px;padding:8px'><span id=s></span> <img src=\"{}\" width=24 height=24></header>", gif_uri(delay_ms));
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 600.0, height: 400.0 });
    engine.set_compositor_layers(&mut page, true);
    let mut canvas = Canvas::new(600, 400);
    let _ = engine.render_damage(&mut page, &mut canvas);
    let frame = |page: &rabbithole_engine::Page| page.display_list.items.iter().find_map(|i| match i {
        rabbithole_engine::layout::DisplayItem::Image { image, .. } if image.is_animated() => Some(image.current_frame()),
        _ => None,
    });
    assert!(frame(&page).is_some(), "the GIF is in the list");
    assert_eq!(page.display_list.animated.len(), 1, "the spinner is a promoted run");
    let mut out: Vec<Step> = Vec::new();
    let mut first = None;
    while !done(&out) {
        std::thread::sleep(Duration::from_millis(pause_ms[out.len() % pause_ms.len()]));
        let before = frame(&page);
        let from = Instant::now();
        let _ = engine.tick(&mut page);
        let to = Instant::now();
        // The first tick starts the GIF's clock, at some moment within it.
        let (start, started) = *first.get_or_insert((from, to));
        let after = frame(&page);
        let moved = after != before;
        let followable = engine.only_animation_changed(&mut page);
        if !followable {
            // Painted again, as the worker does.
            let _ = engine.render_damage(&mut page, &mut canvas);
        }
        out.push(Step {
            at: (from.saturating_duration_since(started).as_millis() as u64, to.duration_since(start).as_millis() as u64),
            frame: after.unwrap(),
            moved,
            followable,
        });
    }
    out
}

#[derive(Debug)]
struct Step {
    /// The GIF's clock at this tick, in ms: between these two.
    at: (u64, u64),
    /// The frame shown after the tick.
    frame: usize,
    /// It is another one than before the tick.
    moved: bool,
    /// Only the animation changed since the last paint.
    followable: bool,
}

#[test]
fn a_gif_that_shows_the_same_frame_does_not_stop_a_spinner_from_following() {
    // Frames last ten seconds: no step shows another one.
    let steps = follow_steps(10_000, &[20], &|s| s.len() == 12);
    assert!(steps.iter().all(|s| !s.moved), "{steps:?}");
    let followed = steps.iter().filter(|s| s.followable).count();
    assert!(followed + 1 >= steps.len(), "followed {followed} of {} steps: {steps:?}", steps.len());
}

#[test]
fn a_gif_that_advances_is_painted_again() {
    // Frames last 100 ms: some steps show another frame, some do not. A slow machine sleeps much
    // longer than asked, and steps that happen to come 200 ms apart see the same frame every time:
    // the pauses differ, and the steps go on until both kinds were seen.
    let end = Instant::now() + Duration::from_secs(30);
    let steps = follow_steps(100, &[60, 25, 95, 40], &|s| s.len() >= 12 && (s.iter().any(|s| s.moved) && s.iter().any(|s| !s.moved) || Instant::now() > end));
    // Whatever the steps, each one shows the frame its time asks for.
    for s in &steps {
        let (from, to) = (s.at.0 / 100, s.at.1 / 100);
        assert!(from != to || s.frame as u64 == from % 2, "frame {} at {:?} ms: {steps:?}", s.frame, s.at);
    }
    assert!(steps.iter().any(|s| s.moved) && steps.iter().any(|s| !s.moved), "{steps:?}");
    // A step is followable exactly when the GIF did not move in it.
    assert!(steps.iter().all(|s| s.followable != s.moved), "{steps:?}");
}
