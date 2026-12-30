//! A frame whose document has no background of its own shows the page under
//! it, and takes the pointer all the same.

use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const BLUE_BOX: &str = "<body style='margin:0'><div id=box style='width:40px;height:40px;background:#00f'></div>";

fn load(body: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let html = format!("<!doctype html><style>html{{background:#fe0}}body{{margin:0}}iframe{{display:block;border:0;width:200px;height:100px}}</style>{body}");
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 200.0, height: 100.0 });
    settle(&engine, &mut page);
    (engine, page)
}

fn settle(engine: &Engine, page: &mut Page) {
    for _ in 0..500 {
        let busy = page.frames_loading();
        engine.tick(page);
        if !busy { break; }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..3 { engine.tick(page); }
}

fn framed(inner: &str) -> String {
    format!("<iframe id=f srcdoc=\"{}\"></iframe>", inner.replace('"', "&quot;"))
}

/// The page's pixels at each point, as `#rrggbb`.
fn colors(engine: &Engine, page: &mut Page, points: &[(u32, u32)]) -> Vec<String> {
    let mut canvas = Canvas::new(200, 100);
    engine.present(page);
    engine.render(page, &mut canvas, 0.0, 0.0);
    points.iter().map(|&(x, y)| format!("#{:06x}", canvas.data[(y * 200 + x) as usize] & 0xff_ffff)).collect()
}

#[test]
fn the_page_shows_where_a_frame_paints_nothing() {
    let (inside, beside) = ((20, 20), (120, 60));
    for (body, expected) in [
        (framed(BLUE_BOX), ["#0000ff", "#ffee00"]),
        // The empty document a script fills in.
        ("<iframe id=f></iframe><script>f.contentDocument.body.innerHTML = '<div style=\"position:absolute;left:0;top:0;width:40px;height:40px;background:#00f\"></div>'</script>".into(), ["#0000ff", "#ffee00"]),
        (framed("<body style='margin:0'><div style='width:40px;height:40px;background:rgba(0,0,0,.5)'></div>"), ["#7f7700", "#ffee00"]),
        (framed(&framed(BLUE_BOX).replace("<iframe", "<style>body{margin:0}iframe{border:0;display:block;height:90px}</style><iframe")), ["#0000ff", "#ffee00"]),
        // A background of its own, wherever it is given.
        (framed("<body style='background:#0f0'>"), ["#00ff00", "#00ff00"]),
        (framed("<style>html{background:#0f0}</style>"), ["#00ff00", "#00ff00"]),
        (framed("<body style='background:linear-gradient(#0f0,#0f0)'>"), ["#00ff00", "#00ff00"]),
        // Another color scheme than the element's.
        (framed("<style>:root{color-scheme:dark}</style><body style='margin:0'><div style='width:40px;height:40px;background:#00f'></div>"), ["#0000ff", "#121212"]),
        (format!("<style>iframe{{color-scheme:dark}}</style>{}", framed("<style>:root{color-scheme:dark}</style><body style='margin:0'><div style='width:40px;height:40px;background:#00f'></div>")), ["#0000ff", "#ffee00"]),
        (format!("<style>iframe{{color-scheme:dark}}</style>{}", framed(BLUE_BOX)), ["#0000ff", "#ffffff"]),
    ] {
        let (engine, mut page) = load(&body);
        let got = colors(&engine, &mut page, &[inside, beside]);
        // (Two passes may round a translucent color by one.)
        let near = |a: &str, b: &str| (1..7).step_by(2).all(|i| {
            let v = |s: &str| i32::from_str_radix(&s[i..i + 2], 16).unwrap();
            (v(a) - v(b)).abs() <= 1
        });
        assert!(got.iter().zip(expected).all(|(a, b)| near(a, b)), "{got:?} for {expected:?}: {body}");
    }
}

/// A page on its own lies on the canvas of its color scheme.
#[test]
fn a_dark_page_without_a_background_is_dark() {
    let boxed = "<body style='margin:0'><div style='width:40px;height:40px;background:#00f'></div>";
    for (style, expected) in [
        (":root{color-scheme:dark;background:none}", "#121212"),
        (":root{color-scheme:dark;background:rgba(0,128,0,.5)}", "#094909"),
        (":root{color-scheme:dark;background:#0f0}", "#00ff00"),
        (":root{color-scheme:dark light;background:none}", "#ffffff"),
        ("html{background:none}body{color-scheme:dark}", "#ffffff"),
        ("html{background:none}", "#ffffff"),
    ] {
        let (engine, mut page) = load(&format!("<style>{style}</style>{boxed}"));
        assert_eq!(colors(&engine, &mut page, &[(20, 20), (120, 60)]), ["#0000ff", expected], "{style}");
    }
}

#[test]
fn effects_on_the_element_apply_to_what_the_frame_paints() {
    let (engine, mut page) = load(&format!("<style>iframe{{opacity:.5}}</style>{}", framed(BLUE_BOX)));
    let got = colors(&engine, &mut page, &[(20, 20), (120, 60)]);
    assert_eq!(got[1], "#ffee00");
    assert!(got[0] == "#7f777f" || got[0] == "#807780" || got[0] == "#807780" || got[0] == "#7f7780" || got[0] == "#80777f", "{got:?}");
}

#[test]
fn a_change_in_a_clear_frame_repaints_what_a_full_paint_gives() {
    let (engine, mut page) = load(&framed(BLUE_BOX));
    let points: Vec<_> = (0..100).step_by(7).flat_map(|y| (0..200).step_by(9).map(move |x| (x, y))).collect();
    colors(&engine, &mut page, &points);
    for (step, inner) in [
        ("d.getElementById('box').style.cssText += ';margin-left:60px;background:rgba(255,0,0,.4)'", "<body style='margin:0'><div style='width:40px;height:40px;margin-left:60px;background:rgba(255,0,0,.4)'></div>"),
        ("d.body.style.background = '#0f0'", "<body style='margin:0;background:#0f0'><div style='width:40px;height:40px;margin-left:60px;background:rgba(255,0,0,.4)'></div>"),
        ("d.body.style.background = ''", "<body style='margin:0'><div style='width:40px;height:40px;margin-left:60px;background:rgba(255,0,0,.4)'></div>"),
        ("d.getElementById('box').remove()", "<body style='margin:0'>"),
    ] {
        engine.eval_in_page(&mut page, &format!("{{ const d = document.getElementById('f').contentDocument; {step} }}"));
        settle(&engine, &mut page);
        let (fresh_engine, mut fresh) = load(&framed(inner));
        assert_eq!(colors(&engine, &mut page, &points), colors(&fresh_engine, &mut fresh, &points), "{step}");
    }
}

#[test]
fn a_clear_frame_takes_the_pointer_in_its_whole_box() {
    let (engine, mut page) = load(&format!("<div style='position:absolute;left:0;top:0;width:200px;height:100px'>under</div><div style='position:relative'>{}</div>", framed(BLUE_BOX)));
    colors(&engine, &mut page, &[]);
    let frame = page.doc.element_by_id("f").unwrap();
    assert_eq!(page.node_at_viewport(120.0, 60.0), Some(frame));
}

/// The whole page at `scale`, painted by damage over `kept`.
fn painted(engine: &Engine, page: &mut Page, kept: &mut Canvas, scale: f32) -> Vec<u32> {
    engine.render_damage_scaled(page, kept, scale);
    kept.data.iter().map(|p| p & 0xff_ffff).collect()
}

/// A frame on a plain background color of its own element is painted once,
/// over that color. It looks as painted the general way, whatever is on, around
/// or between the two, and after each change.
#[test]
fn a_frame_on_its_own_background_color_looks_the_same_painted_once() {
    let inner = "<body style='margin:0;font:16px sans-serif'><div id=box style='width:40px;height:40px;background:#00f'></div><div id=t style='background:rgba(255,0,0,.4);width:120px'>text</div>";
    let plain = "document.getElementById('f').contentDocument.getElementById('box').style.background = '#083'";
    let translucent = "document.getElementById('f').contentDocument.getElementById('t').style.cssText = 'opacity:.6;margin-left:30px'";
    let (mut once, mut wrong) = (0, Vec::new());
    // (style of the frame, markup before and after it, whether one pass is expected
    // at scale 1 and at others)
    for (style, before, after, one_pass) in [
        ("", "", "", [true, true]),
        ("border:3px solid #123;padding:4px 2px", "", "", [true, true]),
        ("border:3px solid #123;border-radius:20px", "", "", [false, false]),
        ("border-radius:30px", "", "", [false, false]),
        ("opacity:.5", "", "", [true, true]),
        ("transform:rotate(10deg)", "", "", [false, false]),
        ("transform:translate(3.5px,2px)", "", "", [true, true]),
        ("transform:translate(3px,2px)", "", "", [true, true]),
        ("border:3px solid #123;transform:translate(3.5px,2px)", "", "", [true, true]),
        ("border:3px solid #123;margin:2.5px 0 0 1.25px;width:150.5px;height:70.75px", "", "", [true, true]),
        ("position:absolute;left:50%;top:50%;width:150px;height:81px;transform:translate(-50%,-50%)", "", "", [true, true]),
        ("position:absolute;left:50%;top:50%;width:150px;height:80px;transform:translate(-50%,-50%)", "", "", [true, true]),
        ("transform:scale(1.5)", "", "", [false, false]),
        ("filter:invert(1)", "", "", [false, false]),
        ("mix-blend-mode:multiply", "", "", [false, false]),
        ("margin:2.5px 0 0 1.25px;width:150.5px;height:70.75px", "", "", [true, true]),
        ("box-shadow:inset 0 0 9px 5px #f0f", "", "", [false, false]),
        ("position:absolute;left:20px;top:10px", "<div style='height:30px;background:#777'></div>", "<div style='position:absolute;left:60px;top:0;width:30px;height:90px;background:rgba(0,255,0,.5)'></div>", [true, true]),
        // Painted between the background and the document: a later block's
        // background, for a frame that is no stacking context.
        ("", "", "<div style='margin-top:-60px;height:40px;background:#f80'></div>", [false, false]),
        ("position:fixed;left:5px;top:5px", "", "<div style='height:500px'></div>", [true, true]),
        ("background-clip:content-box;padding:10px", "", "", [true, true]),
        ("clip-path:circle(40px)", "", "", [false, false]),
        // Clips of an ancestor cut the background and the document.
        ("", "<div style='overflow:hidden;width:150px;height:80px;border-radius:30px'>", "</div>", [false, false]),
        ("", "<div style='overflow:hidden;width:150.3px;height:60.7px;margin:3.4px'>", "</div>", [true, false]),
        ("", "<div style='overflow:hidden;width:150px;height:60px;clip-path:polygon(0 0,100% 0,0 100%)'>", "</div>", [false, false]),
        ("", "<div style='opacity:.5;overflow:hidden;width:150px;height:60px'>", "</div>", [true, false]),
        // An ancestor that clips but does not contain the frame.
        ("position:absolute;left:0;top:0", "<div style='overflow:hidden;width:150px;height:60px'>", "</div>", [true, true]),
        ("transform:translate(5px,5px)", "<div style='overflow:hidden;width:150.3px;height:60.7px;transform:translate(-3px,4px)'>", "</div>", [false, false]),
        ("", "<div style='overflow:hidden;width:150px;height:60px;transform:translate(.5px,.5px)'>", "</div>", [false, false]),
    ] {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let one_pass = one_pass[(scale != 1.0) as usize];
            let scene = |clear_only: bool| {
                let html = framed(inner).replace("<iframe", &format!("<iframe style='background:#7ac;{style}'"));
                let mut engine = Engine::new_bundled_fonts_only();
                engine.scripting = true;
                engine.loader.load_scripts = true;
                engine.device_pixel_ratio = scale;
                let html = format!("<!doctype html><style>html{{background:#fe0}}body{{margin:0}}iframe{{display:block;border:0;width:200px;height:100px}}</style>{before}{html}{after}");
                let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 220.0, height: 120.0 });
                page.incr.clear_frames_only = clear_only;
                settle(&engine, &mut page);
                (engine, page, Canvas::new((220.0 * scale) as u32, (120.0 * scale) as u32))
            };
            let (e1, mut p1, mut c1) = scene(false);
            let (e2, mut p2, mut c2) = scene(true);
            painted(&e1, &mut p1, &mut c1, scale);
            let start = p1.incr.clear_frame_rasters;
            for step in ["0", plain, translucent, "document.getElementById('f').style.marginLeft = '7px'", plain] {
                for (e, p) in [(&e1, &mut p1), (&e2, &mut p2)] {
                    e.eval_in_page(p, step);
                    settle(e, p);
                }
                let (a, b) = (painted(&e1, &mut p1, &mut c1, scale), painted(&e2, &mut p2, &mut c2, scale));
                let far = a.iter().zip(&b).filter(|(a, b)| (0..24).step_by(8).any(|s| ((*a >> s & 255) as i32 - (*b >> s & 255) as i32).abs() > 1)).count();
                if far != 0 {
                    let most = a.iter().zip(&b).enumerate().map(|(i, (a, b))| ((0..24).step_by(8).map(|s| ((*a >> s & 255) as i32 - (*b >> s & 255) as i32).abs()).max().unwrap(), i as u32 % c1.width, i as u32 / c1.width, *a, *b)).filter(|d| d.0 > 1).take(6).map(|(d, x, y, a, b)| format!("{d} at {x},{y} ({a:06x} for {b:06x})")).collect::<Vec<_>>();
                    wrong.push(format!("{style:?} {before:?} {after:?} at {scale} after {step}: {far} pixels differ: {most:?}"));
                }
                // By damage or whole, the same.
                let whole = |e: &Engine, p: &Page| {
                    let mut fresh = Canvas::new(c1.width, c1.height);
                    e.render_scaled(p, &mut fresh, p.page_scroll.0, p.page_scroll.1, scale);
                    fresh.data.iter().map(|p| p & 0xff_ffff).collect::<Vec<_>>()
                };
                let off = |a: &[u32], b: &[u32]| a.iter().zip(b).filter(|(a, b)| a != b).count();
                let (once, twice) = (off(&whole(&e1, &p1), &a), off(&whole(&e2, &p2), &b));
                // (Soft edges between pixels were never the same by damage.)
                if once > twice { wrong.push(format!("{style:?} {before:?} at {scale} after {step}: {once} pixels off by damage, {twice} the general way")); }
            }
            // (Between device pixels too: then the edges alone are painted twice.)
            if (p1.incr.clear_frame_rasters == start) != one_pass { wrong.push(format!("{style:?} {before:?} at {scale}: one pass expected: {one_pass}")); }
            once += one_pass as u32;
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(once >= 18);
}

/// The color under a frame changes and nothing in the frame does.
#[test]
fn a_new_color_under_a_frame_shows_at_once() {
    let (engine, mut page) = load(&framed(BLUE_BOX).replace("<iframe", "<iframe style='background:#7ac'"));
    let at = [(20, 20), (120, 60)];
    assert_eq!(colors(&engine, &mut page, &at), ["#0000ff", "#77aacc"]);
    assert_eq!(colors(&engine, &mut page, &at), ["#0000ff", "#77aacc"]);
    for (background, expected) in [("#123456", "#123456"), ("transparent", "#ffee00"), ("#abcdef", "#abcdef"), ("rgba(0,0,0,.5)", "#7f7700"), ("#7ac", "#77aacc")] {
        engine.eval_in_page(&mut page, &format!("document.getElementById('f').style.background = '{background}'"));
        settle(&engine, &mut page);
        // Also for a paint that only borrows the page.
        let mut canvas = Canvas::new(200, 100);
        engine.render(&page, &mut canvas, 0.0, 0.0);
        let near = |got: u32| (0..24).step_by(8).all(|s| ((got >> s & 255) as i32 - (u32::from_str_radix(&expected[1..], 16).unwrap() >> s & 255) as i32).abs() <= 1);
        assert!(near(canvas.data[60 * 200 + 120]), "{background}: {:06x} before the page is presented", canvas.data[60 * 200 + 120]);
        for _ in 0..2 {
            let got = colors(&engine, &mut page, &at);
            assert_eq!(got[0], "#0000ff");
            assert!(near(u32::from_str_radix(&got[1][1..], 16).unwrap()), "{background}: {got:?}");
        }
    }
}

/// What takes its colors from below it keeps to the general way.
#[test]
fn blending_in_a_frame_does_not_use_the_color_under_it() {
    for inner in ["<body style='margin:0'><div style='width:40px;height:40px;background:#f80;mix-blend-mode:multiply'></div>", "<body style='margin:0'><div style='width:40px;height:40px;backdrop-filter:invert(1)'></div>"] {
        let (engine, mut page) = load(&framed(inner).replace("<iframe", "<iframe style='background:#7ac'"));
        let (e2, mut p2) = load(&framed(inner).replace("<iframe", "<iframe style='background:linear-gradient(#7ac,#7ac)'"));
        let points: Vec<_> = (0..100).step_by(9).flat_map(|y| (0..200).step_by(9).map(move |x| (x, y))).collect();
        for _ in 0..3 {
            assert_eq!(colors(&engine, &mut page, &points), colors(&e2, &mut p2, &points), "{inner}");
        }
    }
}

/// A blurred backdrop is an average of what is below it: the same over the
/// color at once. It is what a document with that background of its own shows,
/// to the pixel. (Two passes round it twice.)
#[test]
fn a_blurred_backdrop_in_a_frame_is_the_same_painted_once() {
    let inner = "<body style='margin:0;font:16px sans-serif'><div style='width:40px;height:40px;background:#083'></div>some text<div style='position:absolute;left:10px;top:20px;width:90px;height:40px;border-radius:8px;background:rgba(255,255,255,.6);backdrop-filter:blur(5px)'></div>";
    let points: Vec<_> = (0..100).flat_map(|y| (0..200).map(move |x| (x, y))).collect();
    let run = |inner: &str, clear_only: bool| {
        let (engine, mut page) = load(&framed(inner).replace("<iframe", "<iframe style='background:#7ac'"));
        page.incr.clear_frames_only = clear_only;
        for _ in 0..2 { colors(&engine, &mut page, &points); }
        let start = page.incr.clear_frame_rasters;
        engine.eval_in_page(&mut page, "document.getElementById('f').contentDocument.body.firstChild.style.background = '#e24'");
        settle(&engine, &mut page);
        (colors(&engine, &mut page, &points), page.incr.clear_frame_rasters - start)
    };
    let own = format!("<style>html{{background:#7ac}}</style>{inner}");
    let ((once, none), (_, some), (own, _)) = (run(inner, false), run(inner, true), run(&own, false));
    assert_eq!((none, some), (0, 1));
    assert_eq!(once, own);
}

/// A document that starts to blend with what is below it is painted the
/// general way in that very paint.
#[test]
fn a_frame_that_starts_blending_is_right_at_once() {
    let points: Vec<_> = (0..100).step_by(9).flat_map(|y| (0..200).step_by(9).map(move |x| (x, y))).collect();
    let run = |clear_only: bool| {
        let (engine, mut page) = load(&framed(BLUE_BOX).replace("<iframe", "<iframe style='background:#7ac'"));
        page.incr.clear_frames_only = clear_only;
        for _ in 0..2 { colors(&engine, &mut page, &points); }
        ["mix-blend-mode:difference;background:#f80", "background:#f80", "backdrop-filter:invert(1)"].map(|style| {
            engine.eval_in_page(&mut page, &format!("document.getElementById('f').contentDocument.getElementById('box').style.cssText = 'width:40px;height:40px;{style}'"));
            settle(&engine, &mut page);
            colors(&engine, &mut page, &points)
        })
    };
    assert_eq!(run(false), run(true));
}

/// The two paintings of a clear frame share what a `filter` in it gives, the
/// first time, when a part changes and at the edges of a frame painted over its
/// own color. It looks as the same content does in the page itself.
#[test]
fn a_filter_in_a_clear_frame_is_worked_out_once() {
    let inner = "<body style='margin:0;font:16px sans-serif'><div id=box style='position:absolute;left:20px;top:10px;width:120px;height:60px;border-radius:9px;background:#fff;filter:drop-shadow(0 10px 8px rgba(0,0,0,.3)) drop-shadow(0 4px 3px rgba(0,0,0,.5))'><div id=t style='margin:9px;width:40px;height:20px;background:#083'></div></div>";
    let steps = ["0", "d.getElementById('t').style.background = '#e24'", "d.getElementById('box').style.left = '45px'", "d.getElementById('box').style.filter = 'blur(3px)'"];
    for (style, rim) in [("", false), ("background:#7ac;transform:translate(3.5px,2px)", true)] {
        for scale in [1.0f32, 2.0] {
            let scene = |body: String| {
                let mut engine = Engine::new_bundled_fonts_only();
                engine.scripting = true;
                engine.loader.load_scripts = true;
                engine.device_pixel_ratio = scale;
                let html = format!("<!doctype html><style>html{{background:#fe0}}body{{margin:0}}#f{{display:block;border:0;width:200px;height:100px;overflow:hidden;position:relative;{style}}}</style>{body}");
                let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 220.0, height: 120.0 });
                settle(&engine, &mut page);
                (engine, page, Canvas::new((220.0 * scale) as u32, (120.0 * scale) as u32))
            };
            let mut before = rabbithole_layout::filters_painted();
            let mut all_taken = 0;
            let (engine, mut page, mut canvas) = scene(framed(inner));
            let (plain, mut direct, mut on_page) = scene(format!("<div id=f>{}</div>", inner.replace("<body style='margin:0;font:16px sans-serif'>", "")));
            for step in steps {
                engine.eval_in_page(&mut page, &format!("{{ const d = document.getElementById('f').contentDocument; {step} }}"));
                plain.eval_in_page(&mut direct, &format!("{{ const d = document; {step} }}"));
                settle(&engine, &mut page);
                let got = painted(&engine, &mut page, &mut canvas, scale);
                let after = rabbithole_layout::filters_painted();
                let (worked, taken) = (after.0 - before.0, after.1 - before.1);
                all_taken += taken;
                assert!(rim || worked == taken && taken > 0, "{style:?} at {scale} after {step}: {worked} worked out, {taken} taken");
                settle(&plain, &mut direct);
                let expected = painted(&plain, &mut direct, &mut on_page, scale);
                let far = got.iter().zip(&expected).filter(|(a, b)| (0..24).step_by(8).any(|s| ((*a >> s & 255) as i32 - (*b >> s & 255) as i32).abs() > 2)).count();
                assert_eq!(far, 0, "{style:?} at {scale} after {step}: pixels that differ");
                before = rabbithole_layout::filters_painted();
            }
            // (Not each change reaches the edges.)
            assert!(all_taken > 0, "{style:?} at {scale}: none taken");
        }
    }
}
